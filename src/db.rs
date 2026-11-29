use crate::clock::{generated_at_line, memory_when};
use crate::config::{EMBEDDING_DIM, Settings, ensure_parent_dir};
use crate::models::*;
use crate::project::ProjectIdentity;
use crate::scrub::{redact_secrets, scrub_and_truncate, scrub_json_bounded, scrub_json_value};
use anyhow::{Context, Result};
use chrono::{Local, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, Once};
use uuid::Uuid;

static SQLITE_VEC_INIT: Once = Once::new();

pub fn register_sqlite_vec() {
    SQLITE_VEC_INIT.call_once(|| unsafe {
        #[allow(clippy::missing_transmute_annotations)]
        rusqlite::ffi::sqlite3_auto_extension(Some(std::mem::transmute(
            sqlite_vec::sqlite3_vec_init as *const (),
        )));
    });
}

pub type ClientHeartbeatMap = HashMap<String, (Option<String>, Option<String>, Option<String>)>;

#[derive(Clone)]
pub struct MemoryDb {
    conn: Arc<Mutex<Connection>>,
}

impl MemoryDb {
    pub fn open(path: &Path) -> Result<Self> {
        register_sqlite_vec();
        ensure_parent_dir(path)?;
        #[cfg(unix)]
        if let Some(parent) = path.parent() {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        let conn = Connection::open(path)
            .with_context(|| format!("Failed to open SQLite DB at {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        db.init_schema()?;
        db.rescrub_once(path)?;
        Ok(db)
    }

    pub fn open_in_memory() -> Result<Self> {
        register_sqlite_vec();
        let conn = Connection::open_in_memory()?;
        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
        };
        db.init_schema()?;
        Ok(db)
    }

    fn init_schema(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute_batch(&format!(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;

            CREATE TABLE IF NOT EXISTS projects (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                remote_url TEXT,
                root_paths_json TEXT NOT NULL DEFAULT '[]',
                privacy_mode TEXT NOT NULL DEFAULT 'full',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                source_client TEXT NOT NULL,
                external_session_id TEXT NOT NULL,
                branch TEXT,
                started_at TEXT NOT NULL,
                ended_at TEXT,
                last_turn_at TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'active',
                UNIQUE(source_client, external_session_id)
            );
            CREATE INDEX IF NOT EXISTS idx_sessions_project ON sessions(project_id, last_turn_at DESC);
            CREATE INDEX IF NOT EXISTS idx_sessions_last_turn ON sessions(last_turn_at DESC);

            CREATE TABLE IF NOT EXISTS raw_events (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                project_id TEXT NOT NULL,
                source_client TEXT NOT NULL,
                event_type TEXT NOT NULL,
                tool_name TEXT,
                payload_json TEXT NOT NULL,
                distilled INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_raw_events_pending ON raw_events(distilled, session_id, created_at);
            CREATE INDEX IF NOT EXISTS idx_raw_events_session ON raw_events(session_id, event_type, created_at DESC, id DESC);
            CREATE INDEX IF NOT EXISTS idx_raw_events_created ON raw_events(created_at);
            CREATE INDEX IF NOT EXISTS idx_raw_events_created_id ON raw_events(created_at DESC, id DESC);

            CREATE TABLE IF NOT EXISTS memories (
                id TEXT PRIMARY KEY,
                scope TEXT NOT NULL DEFAULT 'project',
                project_id TEXT,
                session_id TEXT,
                source_client TEXT NOT NULL DEFAULT 'mcp',
                memory_type TEXT NOT NULL DEFAULT 'pattern',
                title TEXT NOT NULL,
                summary TEXT NOT NULL,
                content TEXT NOT NULL,
                files_json TEXT NOT NULL DEFAULT '[]',
                tags_json TEXT NOT NULL DEFAULT '[]',
                status TEXT NOT NULL DEFAULT 'active',
                superseded_by TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_memories_project ON memories(project_id, status, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_memories_scope ON memories(scope, status, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_memories_client ON memories(source_client, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_memories_session ON memories(session_id);

            CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
                title,
                summary,
                content,
                tags_json,
                files_json,
                content='memories',
                content_rowid='rowid',
                tokenize='unicode61'
            );

            CREATE TRIGGER IF NOT EXISTS memories_ai AFTER INSERT ON memories BEGIN
                INSERT INTO memories_fts(rowid, title, summary, content, tags_json, files_json)
                VALUES (new.rowid, new.title, new.summary, new.content, new.tags_json, new.files_json);
            END;
            CREATE TRIGGER IF NOT EXISTS memories_ad AFTER DELETE ON memories BEGIN
                INSERT INTO memories_fts(memories_fts, rowid, title, summary, content, tags_json, files_json)
                VALUES ('delete', old.rowid, old.title, old.summary, old.content, old.tags_json, old.files_json);
            END;
            CREATE TRIGGER IF NOT EXISTS memories_au AFTER UPDATE ON memories BEGIN
                INSERT INTO memories_fts(memories_fts, rowid, title, summary, content, tags_json, files_json)
                VALUES ('delete', old.rowid, old.title, old.summary, old.content, old.tags_json, old.files_json);
                INSERT INTO memories_fts(rowid, title, summary, content, tags_json, files_json)
                VALUES (new.rowid, new.title, new.summary, new.content, new.tags_json, new.files_json);
            END;

            CREATE VIRTUAL TABLE IF NOT EXISTS memories_vec USING vec0(
                memory_rowid INTEGER PRIMARY KEY,
                embedding float[{EMBEDDING_DIM}] distance_metric=cosine
            );

            CREATE TABLE IF NOT EXISTS usage_ledger (
                id TEXT PRIMARY KEY,
                provider TEXT NOT NULL,
                model TEXT NOT NULL,
                operation TEXT NOT NULL,
                input_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                estimated_cost_usd REAL NOT NULL DEFAULT 0.0,
                session_id TEXT,
                status TEXT NOT NULL DEFAULT 'ok',
                error_message TEXT,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_usage_created ON usage_ledger(created_at DESC);

            CREATE TABLE IF NOT EXISTS client_connections (
                client_id TEXT PRIMARY KEY,
                display_name TEXT NOT NULL,
                detected INTEGER NOT NULL DEFAULT 0,
                connected INTEGER NOT NULL DEFAULT 0,
                needs_manual_step INTEGER NOT NULL DEFAULT 0,
                manual_step_hint TEXT,
                config_paths_json TEXT NOT NULL DEFAULT '[]',
                config_backup_path TEXT,
                last_heartbeat_at TEXT,
                last_event_at TEXT,
                status_note TEXT NOT NULL DEFAULT '',
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS memory_recall_stats (
                memory_id TEXT PRIMARY KEY,
                recall_count INTEGER NOT NULL DEFAULT 0,
                last_recalled_at TEXT,
                clients_json TEXT NOT NULL DEFAULT '[]'
            );
            "
        ))?;
        let norm_done: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = '_meta:clients_normalized_v2'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if norm_done.is_none() {
            normalize_legacy_clients(&conn)?;
            conn.execute(
                "INSERT INTO settings(key, value) VALUES ('_meta:clients_normalized_v2', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![Utc::now().to_rfc3339()],
            )?;
        }
        let has_host: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('sessions') WHERE name = 'host')",
            [],
            |r| r.get(0),
        )?;
        if !has_host {
            conn.execute("ALTER TABLE sessions ADD COLUMN host TEXT", [])?;
        }
        let has_deleted_at: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('memories') WHERE name = 'deleted_at')",
            [],
            |r| r.get(0),
        )?;
        if !has_deleted_at {
            conn.execute("ALTER TABLE memories ADD COLUMN deleted_at TEXT", [])?;
        }
        Ok(())
    }

    /// One-time re-scrub with redaction rules added after data was captured. Logs a dry-run
    /// count first, then backs the database up next to itself before rewriting any row.
    fn rescrub_once(&self, path: &Path) -> Result<()> {
        const FLAG: &str = "rescrub_v1";
        if self.get_meta(FLAG)?.is_some() {
            return Ok(());
        }
        let conn = self.conn.lock().unwrap();
        let mut events = Vec::new();
        let mut stmt = conn.prepare("SELECT id, payload_json FROM raw_events")?;
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (id, payload) = row?;
            let clean = match serde_json::from_str::<serde_json::Value>(&payload) {
                Ok(v) => scrub_json_value(&v, usize::MAX).to_string(),
                Err(_) => redact_secrets(&payload),
            };
            if clean != payload {
                events.push((id, clean));
            }
        }
        drop(stmt);
        let mut memories = Vec::new();
        let mut stmt = conn.prepare("SELECT id, title, summary, content FROM memories")?;
        for row in stmt.query_map([], |r| {
            Ok([r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?])
        })? {
            let [id, title, summary, content] = row?;
            let clean = [&title, &summary, &content].map(|t| redact_secrets(t));
            if clean != [title, summary, content] {
                memories.push((id, clean));
            }
        }
        drop(stmt);
        tracing::info!(
            raw_events = events.len(),
            memories = memories.len(),
            "Re-scrub dry run: stored rows with newly redactable secrets"
        );
        if !events.is_empty() || !memories.is_empty() {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let backup = path.with_file_name(format!(
                "{name}.pre-rescrub-{}.backup",
                Utc::now().format("%Y%m%dT%H%M%SZ")
            ));
            conn.execute("VACUUM INTO ?1", params![backup.to_string_lossy()])?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&backup, std::fs::Permissions::from_mode(0o600))?;
            }
            // Memory updates fire the FTS triggers, so search drops the old text too.
            let tx = conn.unchecked_transaction()?;
            for (id, payload) in &events {
                tx.execute(
                    "UPDATE raw_events SET payload_json = ?2 WHERE id = ?1",
                    params![id, payload],
                )?;
            }
            for (id, [title, summary, content]) in &memories {
                tx.execute(
                    "UPDATE memories SET title = ?2, summary = ?3, content = ?4 WHERE id = ?1",
                    params![id, title, summary, content],
                )?;
                tx.execute(
                    "DELETE FROM memories_vec WHERE memory_rowid = (SELECT rowid FROM memories WHERE id = ?1)",
                    params![id],
                )?;
            }
            tx.commit()?;
            tracing::info!(backup = %backup.display(), "Re-scrub applied");
        }
        drop(conn);
        self.set_meta(FLAG, &Utc::now().to_rfc3339())
    }

    // --- Settings ---

    pub fn get_settings(&self) -> Result<Settings> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT key, value FROM settings")?;
        let mut map = HashMap::new();
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (k, v) = row?;
            map.insert(k, v);
        }
        Ok(Settings::from_map(&map))
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        for (k, v) in settings.to_map() {
            tx.execute(
                "INSERT INTO settings(key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![k, v],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Auto-skip Onboarding once for users upgrading from versions before `onboarding_completed` existed.
    pub fn seed_onboarding_if_existing(&self, has_configured_clients: bool) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let existing: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'onboarding_completed'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(val) = existing {
            return Ok(val == "true" || val == "1");
        }
        let has_data = has_existing_user_data_locked(&conn)?;
        if has_data || has_configured_clients {
            conn.execute(
                "INSERT INTO settings(key, value) VALUES ('onboarding_completed', 'true')
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [],
            )?;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn has_existing_user_data(&self) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        has_existing_user_data_locked(&conn)
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT value FROM settings WHERE key = ?1",
            params![format!("_meta:{key}")],
            |r| r.get(0),
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO settings(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![format!("_meta:{key}"), value],
        )?;
        Ok(())
    }

    // --- Projects & Sessions ---

    pub fn upsert_project(&self, ident: &ProjectIdentity) -> Result<Project> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();

        struct ExistingProject {
            id: String,
            remote_url: Option<String>,
            paths_json: String,
            privacy_mode: String,
            created_at: String,
        }
        let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<ExistingProject> {
            Ok(ExistingProject {
                id: r.get(0)?,
                remote_url: r.get(1)?,
                paths_json: r.get(2)?,
                privacy_mode: r.get(3)?,
                created_at: r.get(4)?,
            })
        };

        let existing_by_id = conn
            .query_row(
                "SELECT id, remote_url, root_paths_json, privacy_mode, created_at FROM projects WHERE id = ?1",
                params![ident.id],
                map_row,
            )
            .optional()?;
        let existing = match existing_by_id {
            Some(found) => Some(found),
            None => conn
                .query_row(
                    "SELECT id, remote_url, root_paths_json, privacy_mode, created_at FROM projects
                     WHERE EXISTS (
                         SELECT 1 FROM json_each(CASE WHEN json_valid(root_paths_json) THEN root_paths_json END)
                         WHERE type = 'text' AND value = ?1
                     )
                     ORDER BY updated_at DESC LIMIT 1",
                    params![ident.root_path],
                    map_row,
                )
                .optional()?,
        };

        if let Some(proj) = existing {
            let mut paths: Vec<String> = serde_json::from_str(&proj.paths_json).unwrap_or_default();
            if !paths.iter().any(|p| p == &ident.root_path) {
                paths.push(ident.root_path.clone());
            }
            let updated_json = serde_json::to_string(&paths)?;
            conn.execute(
                "UPDATE projects SET name = ?2, remote_url = COALESCE(?3, remote_url),
                 root_paths_json = ?4, updated_at = ?5 WHERE id = ?1",
                params![proj.id, ident.name, ident.remote_url, updated_json, now],
            )?;
            Ok(Project {
                id: proj.id,
                name: ident.name.clone(),
                remote_url: ident.remote_url.clone().or(proj.remote_url),
                root_paths: paths,
                privacy_mode: proj.privacy_mode,
                created_at: proj.created_at,
                updated_at: now,
            })
        } else {
            let paths = vec![ident.root_path.clone()];
            let paths_json = serde_json::to_string(&paths)?;
            conn.execute(
                "INSERT INTO projects(id, name, remote_url, root_paths_json, privacy_mode, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 'full', ?5, ?5)",
                params![ident.id, ident.name, ident.remote_url, paths_json, now],
            )?;
            Ok(Project {
                id: ident.id.clone(),
                name: ident.name.clone(),
                remote_url: ident.remote_url.clone(),
                root_paths: paths,
                privacy_mode: "full".into(),
                created_at: now.clone(),
                updated_at: now,
            })
        }
    }

    pub fn list_projects(&self) -> Result<Vec<Project>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, remote_url, root_paths_json, privacy_mode, created_at, updated_at
             FROM projects ORDER BY updated_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            let paths_json: String = r.get(3)?;
            Ok(Project {
                id: r.get(0)?,
                name: r.get(1)?,
                remote_url: r.get(2)?,
                root_paths: serde_json::from_str(&paths_json).unwrap_or_default(),
                privacy_mode: r.get(4)?,
                created_at: r.get(5)?,
                updated_at: r.get(6)?,
            })
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn get_project(&self, id: &str) -> Result<Option<Project>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT id, name, remote_url, root_paths_json, privacy_mode, created_at, updated_at
             FROM projects WHERE id = ?1",
            params![id],
            |r| {
                let paths_json: String = r.get(3)?;
                Ok(Project {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    remote_url: r.get(2)?,
                    root_paths: serde_json::from_str(&paths_json).unwrap_or_default(),
                    privacy_mode: r.get(4)?,
                    created_at: r.get(5)?,
                    updated_at: r.get(6)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn set_project_privacy(&self, project_id: &str, mode: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let normalized = normalize_privacy_mode(mode);
        let now = Utc::now().to_rfc3339();
        let rows = conn.execute(
            "UPDATE projects SET privacy_mode = ?2, updated_at = ?3 WHERE id = ?1",
            params![project_id, normalized, now],
        )?;
        Ok(rows > 0)
    }

    pub fn is_project_local_only(&self, project_id: Option<&str>) -> bool {
        project_id.is_some_and(|pid| {
            self.get_project(pid)
                .ok()
                .flatten()
                .is_none_or(|p| p.privacy_mode == "local_only")
        })
    }

    pub fn upsert_session(
        &self,
        project_id: &str,
        source_client: &str,
        external_session_id: &str,
        branch: Option<&str>,
    ) -> Result<Session> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        let client = normalize_client(Some(source_client));

        let existing: Option<Session> = conn
            .query_row(
                "SELECT id, project_id, source_client, external_session_id, branch, started_at, ended_at, last_turn_at, status
                 FROM sessions WHERE source_client = ?1 AND external_session_id = ?2",
                params![client, external_session_id],
                row_to_session,
            )
            .optional()?;

        if let Some(mut s) = existing {
            conn.execute(
                "UPDATE sessions SET last_turn_at = ?2, branch = COALESCE(?3, branch), status = 'active' WHERE id = ?1",
                params![s.id, now, branch],
            )?;
            s.last_turn_at = now;
            if let Some(b) = branch {
                s.branch = Some(b.to_string());
            }
            s.status = "active".into();
            return Ok(s);
        }

        let id = format!("sess_{}", Uuid::now_v7().simple());
        conn.execute(
            "INSERT INTO sessions(id, project_id, source_client, external_session_id, branch, started_at, last_turn_at, status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, 'active')",
            params![id, project_id, client, external_session_id, branch, now],
        )?;
        Ok(Session {
            id,
            project_id: project_id.to_string(),
            source_client: client,
            external_session_id: external_session_id.to_string(),
            branch: branch.map(ToOwned::to_owned),
            started_at: now.clone(),
            ended_at: None,
            last_turn_at: now,
            status: "active".into(),
        })
    }

    pub fn set_session_host(&self, session_id: &str, host: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE sessions SET host = ?2 WHERE id = ?1 AND host IS NOT ?2",
            params![session_id, host],
        )?;
        Ok(())
    }

    pub fn end_session(&self, session_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "UPDATE sessions SET status = 'ended', ended_at = ?2 WHERE id = ?1",
            params![session_id, now],
        )?;
        Ok(())
    }

    pub fn list_sessions_paged(
        &self,
        project_id: Option<&str>,
        client: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<SessionSummary>, usize)> {
        let limit = limit.clamp(1, 100) as i64;
        let offset = offset as i64;
        let client = client.map(|c| normalize_client(Some(c)));
        let conn = self.conn.lock().unwrap();
        let total: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sessions s
             WHERE (?1 IS NULL OR s.project_id = ?1) AND (?2 IS NULL OR s.source_client = ?2)",
            params![project_id, client],
            |r| r.get(0),
        )?;
        // Select the page first so the per-session counts run only for its rows.
        let mut stmt = conn.prepare(
            "WITH page AS (
                SELECT * FROM sessions s
                WHERE (?1 IS NULL OR s.project_id = ?1) AND (?2 IS NULL OR s.source_client = ?2)
                ORDER BY s.last_turn_at DESC, s.id
                LIMIT ?3 OFFSET ?4
             )
             SELECT s.id, s.project_id, p.name, s.source_client, s.host, s.branch,
                    s.started_at, s.ended_at, s.last_turn_at,
                    CASE WHEN s.ended_at IS NOT NULL OR s.status = 'ended' THEN 'ended'
                         WHEN s.last_turn_at >= ?5 THEN 'active' ELSE 'idle' END,
                    (SELECT COUNT(*) FROM raw_events r WHERE r.session_id = s.id AND r.distilled = 0),
                    (SELECT COUNT(*) FROM memories m WHERE m.session_id = s.id AND m.status != 'deleted')
             FROM page s
             LEFT JOIN projects p ON p.id = s.project_id
             ORDER BY s.last_turn_at DESC, s.id",
        )?;
        let rows = stmt.query_map(
            params![project_id, client, limit, offset, active_cutoff()],
            |r| {
                Ok(SessionSummary {
                    id: r.get(0)?,
                    project_id: r.get(1)?,
                    project_name: r.get(2)?,
                    source_client: r.get(3)?,
                    host: r.get(4)?,
                    branch: r.get(5)?,
                    started_at: r.get(6)?,
                    ended_at: r.get(7)?,
                    last_turn_at: r.get(8)?,
                    status: r.get(9)?,
                    pending_events: r.get(10)?,
                    memory_count: r.get(11)?,
                })
            },
        )?;
        Ok((rows.filter_map(Result::ok).collect(), total.max(0) as usize))
    }

    // --- Raw Events (0-token capture) ---

    pub fn insert_raw_event(
        &self,
        session_id: &str,
        project_id: &str,
        source_client: &str,
        event_type: &str,
        tool_name: Option<&str>,
        payload_json: &str,
    ) -> Result<RawEvent> {
        self.insert_event(
            session_id,
            project_id,
            source_client,
            event_type,
            tool_name,
            payload_json,
            false,
        )
    }

    /// An event the Daemon produced itself (ADR 0003): stored already distilled, so it is never
    /// Distillation input, and it never touches the session's last activity.
    pub fn insert_daemon_event(
        &self,
        session_id: &str,
        project_id: &str,
        source_client: &str,
        event_type: &str,
        payload_json: &str,
    ) -> Result<RawEvent> {
        self.insert_event(
            session_id,
            project_id,
            source_client,
            event_type,
            None,
            payload_json,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_event(
        &self,
        session_id: &str,
        project_id: &str,
        source_client: &str,
        event_type: &str,
        tool_name: Option<&str>,
        payload_json: &str,
        daemon: bool,
    ) -> Result<RawEvent> {
        let conn = self.conn.lock().unwrap();
        let id = format!("evt_{}", Uuid::now_v7().simple());
        let now = Utc::now().to_rfc3339();
        let client = normalize_client(Some(source_client));
        // Truncate per field so a stored payload stays valid JSON and previews keep working.
        let clean_payload = match serde_json::from_str::<serde_json::Value>(payload_json) {
            Ok(v) => scrub_json_bounded(&v, 6_000),
            Err(_) => scrub_and_truncate(payload_json, 6_000),
        };
        conn.execute(
            "INSERT INTO raw_events(id, session_id, project_id, source_client, event_type, tool_name, payload_json, distilled, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![id, session_id, project_id, client, event_type, tool_name, clean_payload, daemon, now],
        )?;
        if !daemon {
            conn.execute(
                "UPDATE sessions SET last_turn_at = ?2 WHERE id = ?1",
                params![session_id, now],
            )?;
        }
        Ok(RawEvent {
            id,
            session_id: session_id.to_string(),
            project_id: project_id.to_string(),
            source_client: client,
            event_type: event_type.to_string(),
            tool_name: tool_name.map(ToOwned::to_owned),
            payload_json: clean_payload,
            distilled: daemon,
            created_at: now,
        })
    }

    pub fn pending_events_for_session(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<RawEvent>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, project_id, source_client, event_type, tool_name, payload_json, distilled, created_at
             FROM raw_events WHERE session_id = ?1 AND distilled = 0
             ORDER BY created_at ASC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![session_id, limit as i64], row_to_raw_event)?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn sessions_with_idle_pending_events(&self, idle_seconds: i64) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let cutoff = (Utc::now() - chrono::Duration::seconds(idle_seconds)).to_rfc3339();
        let mut stmt = conn.prepare(
            "SELECT r.session_id
             FROM raw_events r
             WHERE r.distilled = 0
             GROUP BY r.session_id
             HAVING MAX(r.created_at) <= ?1
             LIMIT 10",
        )?;
        let rows = stmt.query_map(params![cutoff], |r| r.get::<_, String>(0))?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn sessions_with_any_pending_events(&self, limit: usize) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let limit = limit.clamp(1, 50) as i64;
        let mut stmt = conn.prepare(
            "SELECT r.session_id
             FROM raw_events r
             WHERE r.distilled = 0
             GROUP BY r.session_id
             ORDER BY MAX(r.created_at) DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit], |r| r.get::<_, String>(0))?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn recent_raw_events(
        &self,
        project_id: Option<&str>,
        client: Option<&str>,
        limit: usize,
    ) -> Result<Vec<RawEventView>> {
        self.recent_raw_events_paged(project_id, client, None, limit.clamp(1, 100), None)
            .map(|(events, _, _)| events)
    }

    pub fn recent_raw_events_paged(
        &self,
        project_id: Option<&str>,
        client: Option<&str>,
        kind: Option<&str>,
        limit: usize,
        before: Option<&str>,
    ) -> Result<(Vec<RawEventView>, usize, Option<String>)> {
        let limit = limit.clamp(1, 200);
        let norm_client = client.map(|c| normalize_client(Some(c)));
        let (before_ts, before_id) = match before
            .and_then(|c| c.split_once('~'))
            .filter(|(ts, id)| !ts.is_empty() && !id.is_empty())
        {
            Some((ts, id)) => (Some(ts), Some(id)),
            None => (None, None),
        };
        let kind_clause = match kind.map(str::trim) {
            Some("signal") => {
                "AND r.event_type IN ('prompt', 'turn_stop', 'tool_error', 'distill_result', 'recall')"
            }
            Some("prompts") => "AND r.event_type = 'prompt'",
            Some("tools") => "AND r.event_type IN ('tool_use', 'tool_error')",
            Some("turn_end") => "AND r.event_type = 'turn_stop'",
            Some("distill") => "AND r.event_type = 'distill_result'",
            Some("recall") => "AND r.event_type = 'recall'",
            _ => "",
        };
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let count_sql = format!(
            "SELECT COUNT(*) FROM raw_events r
             WHERE (?1 IS NULL OR r.project_id = ?1)
               AND (?2 IS NULL OR r.source_client = ?2)
               {kind_clause}"
        );
        let total: i64 =
            tx.query_row(&count_sql, params![project_id, norm_client], |r| r.get(0))?;
        let query_sql = format!(
            "SELECT r.id, r.session_id, r.project_id, p.name, r.source_client,
                    r.event_type, r.tool_name, r.payload_json, r.distilled, r.created_at
             FROM raw_events r
             LEFT JOIN projects p ON p.id = r.project_id
             WHERE (?1 IS NULL OR r.project_id = ?1)
               AND (?2 IS NULL OR r.source_client = ?2)
               {kind_clause}
               AND (?3 IS NULL OR r.created_at < ?3 OR (r.created_at = ?3 AND r.id < ?4))
             ORDER BY r.created_at DESC, r.id DESC
             LIMIT ?5"
        );
        let mut items: Vec<RawEventView> = {
            let mut stmt = tx.prepare(&query_sql)?;
            stmt.query_map(
                params![
                    project_id,
                    norm_client,
                    before_ts,
                    before_id,
                    (limit + 1) as i64
                ],
                |r| {
                    let event_type: String = r.get(5)?;
                    let tool_name: Option<String> = r.get(6)?;
                    let payload_json: String = r.get(7)?;
                    Ok(RawEventView {
                        id: r.get(0)?,
                        session_id: r.get(1)?,
                        project_id: r.get(2)?,
                        project_name: r.get(3)?,
                        source_client: r.get(4)?,
                        preview: summarize_raw_payload(
                            &event_type,
                            tool_name.as_deref(),
                            &payload_json,
                        ),
                        event_type,
                        tool_name,
                        distilled: r.get::<_, i64>(8)? != 0,
                        created_at: r.get(9)?,
                    })
                },
            )?
            .filter_map(Result::ok)
            .collect()
        };
        tx.commit()?;
        let has_more = items.len() > limit;
        if has_more {
            items.truncate(limit);
        }
        let next_cursor = if has_more {
            items.last().map(|r| format!("{}~{}", r.created_at, r.id))
        } else {
            None
        };
        Ok((items, total.max(0) as usize, next_cursor))
    }

    pub fn mark_events_distilled(&self, event_ids: &[String]) -> Result<()> {
        if event_ids.is_empty() {
            return Ok(());
        }
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        for id in event_ids {
            tx.execute(
                "UPDATE raw_events SET distilled = 1 WHERE id = ?1",
                params![id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn prune_old_raw_events(&self, retention_days: i64) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let cutoff_distilled =
            (Utc::now() - chrono::Duration::days(retention_days.max(1))).to_rfc3339();
        let cutoff_stale =
            (Utc::now() - chrono::Duration::days((retention_days * 2).max(2))).to_rfc3339();
        let n1 = conn.execute(
            "DELETE FROM raw_events WHERE distilled = 1 AND created_at < ?1",
            params![cutoff_distilled],
        )?;
        let n2 = conn.execute(
            "DELETE FROM raw_events WHERE created_at < ?1",
            params![cutoff_stale],
        )?;
        Ok(n1 + n2)
    }

    // --- Memories CRUD + Embeddings ---

    pub fn create_memory(
        &self,
        input: NewMemoryInput,
        embedding: Option<&[f32]>,
    ) -> Result<Memory> {
        let conn = self.conn.lock().unwrap();
        let id = format!("mem_{}", Uuid::now_v7().simple());
        let now = Utc::now().to_rfc3339();
        let project_id = input.project_id.clone().filter(|p| !p.trim().is_empty());
        let mut scope = normalize_scope(input.scope.as_deref(), project_id.as_deref()).to_string();
        let project_id = if scope == "global" || project_id.is_none() {
            scope = "global".into();
            None
        } else {
            project_id
        };
        let source_client = normalize_client(input.source_client.as_deref());
        let memory_type = normalize_memory_type(&input.memory_type).to_string();
        let status = normalize_status(input.status.as_deref()).to_string();
        let title = scrub_and_truncate(&input.title, 200);
        let summary = scrub_and_truncate(&input.summary, 500);
        let content = scrub_and_truncate(&input.content, 16_000);
        let files: Vec<String> = input
            .files
            .unwrap_or_default()
            .into_iter()
            .map(|f| redact_secrets(&f))
            .take(50)
            .collect();
        let tags: Vec<String> = input
            .tags
            .unwrap_or_default()
            .into_iter()
            .map(|t| redact_secrets(&t).to_ascii_lowercase())
            .take(30)
            .collect();
        let files_json = serde_json::to_string(&files)?;
        let tags_json = serde_json::to_string(&tags)?;

        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO memories(id, scope, project_id, session_id, source_client, memory_type, title, summary, content, files_json, tags_json, status, superseded_by, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL, ?13, ?13)",
            params![
                id,
                scope,
                project_id,
                input.session_id,
                source_client,
                memory_type,
                title,
                summary,
                content,
                files_json,
                tags_json,
                status,
                now
            ],
        )?;
        let rowid = tx.last_insert_rowid();

        if let Some(vec) = embedding
            && vec.len() == EMBEDDING_DIM
        {
            let bytes = vec_to_le_bytes(vec);
            tx.execute(
                "INSERT OR REPLACE INTO memories_vec(memory_rowid, embedding) VALUES (?1, ?2)",
                params![rowid, bytes],
            )?;
        }

        if let Some(old_id) = input.supersedes_id.as_deref()
            && !old_id.trim().is_empty()
        {
            // Only an active memory in the same scope and project can be replaced.
            tx.execute(
                "UPDATE memories SET status = 'superseded', superseded_by = ?2, updated_at = ?3
                 WHERE id = ?1 AND status = 'active' AND scope = ?4 AND project_id IS ?5",
                params![old_id, id, now, scope, project_id],
            )?;
        }

        tx.commit()?;

        let project_name = project_id.as_deref().and_then(|pid| {
            conn.query_row(
                "SELECT name FROM projects WHERE id = ?1",
                params![pid],
                |r| r.get::<_, String>(0),
            )
            .ok()
        });

        Ok(Memory {
            id,
            scope,
            project_id,
            project_name,
            session_id: input.session_id,
            source_client,
            memory_type,
            title,
            summary,
            content,
            files,
            tags,
            status,
            superseded_by: None,
            recall_count: 0,
            last_recalled_at: None,
            last_recalled_clients: Vec::new(),
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub fn set_memory_embedding(&self, memory_id: &str, embedding: &[f32]) -> Result<()> {
        if embedding.len() != EMBEDDING_DIM {
            return Ok(());
        }
        let conn = self.conn.lock().unwrap();
        if let Some(rowid) = conn
            .query_row(
                "SELECT rowid FROM memories WHERE id = ?1 AND status != 'deleted'",
                params![memory_id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
        {
            let bytes = vec_to_le_bytes(embedding);
            conn.execute(
                "INSERT OR REPLACE INTO memories_vec(memory_rowid, embedding) VALUES (?1, ?2)",
                params![rowid, bytes],
            )?;
        }
        Ok(())
    }

    pub fn get_memories_by_ids(&self, ids: &[String]) -> Result<Vec<Memory>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock().unwrap();
        let mut out = Vec::with_capacity(ids.len());
        let sql = format!("{MEMORY_SELECT} WHERE m.id = ?1 AND m.status != 'deleted'");
        let mut stmt = conn.prepare(&sql)?;
        for id in ids {
            if let Some(mem) = stmt.query_row(params![id], row_to_memory).optional()? {
                out.push(mem);
            }
        }
        Ok(out)
    }

    pub fn record_memory_recalls(&self, ids: &[String], client: &str) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut seen = HashSet::new();
        let unique_ids: Vec<&str> = ids
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && seen.insert(*s))
            .collect();
        if unique_ids.is_empty() {
            return Ok(());
        }
        let norm_client = normalize_client(Some(client));
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        for id in unique_ids {
            let existing: Option<(i64, String)> = tx
                .query_row(
                    "SELECT recall_count, clients_json FROM memory_recall_stats WHERE memory_id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((count, clients_json)) = existing {
                let mut clients: Vec<String> =
                    serde_json::from_str(&clients_json).unwrap_or_default();
                clients.retain(|c| c != &norm_client);
                clients.insert(0, norm_client.clone());
                clients.truncate(8);
                let updated_clients = serde_json::to_string(&clients)?;
                tx.execute(
                    "UPDATE memory_recall_stats
                     SET recall_count = ?2, last_recalled_at = ?3, clients_json = ?4
                     WHERE memory_id = ?1",
                    params![id, count + 1, now, updated_clients],
                )?;
            } else {
                let clients_json = serde_json::to_string(&vec![norm_client.clone()])?;
                tx.execute(
                    "INSERT INTO memory_recall_stats(memory_id, recall_count, last_recalled_at, clients_json)
                     VALUES (?1, 1, ?2, ?3)",
                    params![id, now, clients_json],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn update_memory(&self, id: &str, patch: UpdateMemoryInput) -> Result<Option<Memory>> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let mem_sql = format!("{MEMORY_SELECT} WHERE m.id = ?1 AND m.status != 'deleted'");
        let existing = tx
            .query_row(&mem_sql, params![id], row_to_memory)
            .optional()?;
        let Some(mut mem) = existing else {
            return Ok(None);
        };
        let text_changed =
            patch.title.is_some() || patch.summary.is_some() || patch.content.is_some();
        if let Some(st) = patch.status {
            mem.status = normalize_status(Some(&st)).to_string();
        }
        if let Some(t) = patch.title {
            mem.title = scrub_and_truncate(&t, 200);
        }
        if let Some(s) = patch.summary {
            mem.summary = scrub_and_truncate(&s, 500);
        }
        if let Some(c) = patch.content {
            mem.content = scrub_and_truncate(&c, 16_000);
        }
        if let Some(f) = patch.files {
            mem.files = f.into_iter().map(|x| redact_secrets(&x)).take(50).collect();
        }
        if let Some(t) = patch.tags {
            mem.tags = t
                .into_iter()
                .map(|x| redact_secrets(&x).to_ascii_lowercase())
                .take(30)
                .collect();
        }
        if let Some(sup) = patch.superseded_by {
            mem.superseded_by = if sup.trim().is_empty() {
                None
            } else {
                mem.status = "superseded".into();
                Some(sup)
            };
        }
        mem.updated_at = Utc::now().to_rfc3339();
        let deleted_at = if mem.status == "deleted" {
            mem.title.clear();
            mem.summary.clear();
            mem.content.clear();
            mem.files.clear();
            mem.tags.clear();
            mem.superseded_by = None;
            Some(mem.updated_at.clone())
        } else {
            None
        };

        let files_json = serde_json::to_string(&mem.files)?;
        let tags_json = serde_json::to_string(&mem.tags)?;
        tx.execute(
            "UPDATE memories
             SET title = ?2, summary = ?3, content = ?4, files_json = ?5, tags_json = ?6,
                 status = ?7, superseded_by = ?8, updated_at = ?9, deleted_at = ?10
             WHERE id = ?1",
            params![
                mem.id,
                mem.title,
                mem.summary,
                mem.content,
                files_json,
                tags_json,
                mem.status,
                mem.superseded_by,
                mem.updated_at,
                deleted_at
            ],
        )?;
        if text_changed || mem.status == "deleted" {
            // Drop stale vector immediately so FTS5 matches edited text until re-embedded.
            tx.execute(
                "DELETE FROM memories_vec WHERE memory_rowid = (SELECT rowid FROM memories WHERE id = ?1)",
                params![mem.id],
            )?;
        }
        if mem.status == "deleted" {
            tx.execute(
                "DELETE FROM memory_recall_stats WHERE memory_id = ?1",
                params![mem.id],
            )?;
        }
        tx.commit()?;
        Ok(Some(mem))
    }

    pub fn delete_memory(&self, id: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        if let Some((rowid, status)) = tx
            .query_row(
                "SELECT rowid, status FROM memories WHERE id = ?1",
                params![id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
            && status != "deleted"
        {
            let now = Utc::now().to_rfc3339();
            tx.execute(
                "DELETE FROM memories_vec WHERE memory_rowid = ?1",
                params![rowid],
            )?;
            tx.execute(
                "DELETE FROM memory_recall_stats WHERE memory_id = ?1",
                params![id],
            )?;
            tx.execute(
                "UPDATE memories
                 SET title = '', summary = '', content = '', files_json = '[]', tags_json = '[]',
                     status = 'deleted', superseded_by = NULL, updated_at = ?2, deleted_at = ?2
                 WHERE id = ?1",
                params![id, now],
            )?;
            tx.commit()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Hybrid FTS5 (BM25) + sqlite-vec (cosine) search fused with Reciprocal Rank Fusion (RRF).
    pub fn search_memories(
        &self,
        filter: &SearchFilter,
        query_embedding: Option<&[f32]>,
    ) -> Result<Vec<MemoryHit>> {
        self.search_memories_paged(filter, query_embedding)
            .map(|(hits, _)| hits)
    }

    pub fn search_memories_paged(
        &self,
        filter: &SearchFilter,
        query_embedding: Option<&[f32]>,
    ) -> Result<(Vec<MemoryHit>, usize)> {
        let limit = filter.limit.unwrap_or(20).clamp(1, 250);
        let offset = filter.offset.unwrap_or(0);
        let include_inactive = filter.include_inactive.unwrap_or(false);
        let query = filter.query.as_deref().unwrap_or("").trim();

        let conn = self.conn.lock().unwrap();
        if query.is_empty() {
            return list_recent_memories_locked(&conn, filter, include_inactive, limit, offset);
        }

        let matches = Self::ranked_memory_matches(&conn, filter, query, query_embedding)?;
        let total = matches.len();
        let page = matches
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|record| record.hit)
            .collect();
        Ok((page, total))
    }

    fn ranked_memory_matches(
        conn: &Connection,
        filter: &SearchFilter,
        query: &str,
        query_embedding: Option<&[f32]>,
    ) -> Result<Vec<GraphNodeRecord>> {
        let include_inactive = filter.include_inactive.unwrap_or(false);
        let mut rrf_scores: HashMap<i64, f64> = HashMap::new();

        // 1. FTS5 BM25 pass
        if let Some(fts_query) = sanitize_fts_query(query) {
            let mut stmt = conn.prepare(&format!(
                "SELECT m.rowid FROM memories_fts
                     JOIN memories m ON m.rowid = memories_fts.rowid
                     WHERE memories_fts MATCH ?1 AND {MEMORY_FILTER_PREDICATE}
                     ORDER BY bm25(memories_fts) LIMIT 60"
            ))?;
            let rows = stmt
                .query_map(
                    memory_filter_params(fts_query, filter, include_inactive),
                    |r| r.get::<_, i64>(0),
                )?
                .filter_map(Result::ok);
            for (rank, rowid) in rows.enumerate() {
                *rrf_scores.entry(rowid).or_insert(0.0) += 1.0 / (60.0 + (rank as f64) + 1.0);
            }
        }

        // 2. sqlite-vec KNN pass (when embedding available)
        if let Some(vec) = query_embedding
            && vec.len() == EMBEDDING_DIM
        {
            let bytes = vec_to_le_bytes(vec);
            let mut stmt = conn.prepare(
                &format!(
                    "SELECT memory_rowid, distance FROM memories_vec
                     WHERE embedding MATCH ?1 AND k = 60
                       AND memory_rowid IN (SELECT m.rowid FROM memories m WHERE {MEMORY_FILTER_PREDICATE})
                     ORDER BY distance ASC"
                ),
            )?;
            if let Ok(rows) = stmt
                .query_map(memory_filter_params(bytes, filter, include_inactive), |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?))
                })
            {
                for (rank, item) in rows.filter_map(Result::ok).enumerate() {
                    let (rowid, distance) = item;
                    if distance < 0.85 {
                        *rrf_scores.entry(rowid).or_insert(0.0) +=
                            1.0 / (60.0 + (rank as f64) + 1.0);
                    }
                }
            }
        }

        // 3. Substring LIKE fallback if FTS5 & vector found nothing (e.g. exact path/symbol substring)
        if rrf_scores.is_empty() {
            let escaped = query
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            let like = format!("%{escaped}%");
            let mut stmt = conn.prepare(&format!(
                "SELECT m.rowid FROM memories m
                     WHERE (m.title LIKE ?1 ESCAPE '\\' OR m.summary LIKE ?1 ESCAPE '\\'
                            OR m.content LIKE ?1 ESCAPE '\\' OR m.files_json LIKE ?1 ESCAPE '\\')
                       AND {MEMORY_FILTER_PREDICATE}
                     ORDER BY m.updated_at DESC LIMIT 40"
            ))?;
            let rows = stmt
                .query_map(memory_filter_params(like, filter, include_inactive), |r| {
                    r.get::<_, i64>(0)
                })?
                .filter_map(Result::ok);
            for (rank, rowid) in rows.enumerate() {
                *rrf_scores.entry(rowid).or_insert(0.0) += 0.5 / (60.0 + (rank as f64) + 1.0);
            }
        }

        let mut matches = Vec::new();
        let sql = format!("{GRAPH_NODE_SELECT} WHERE m.rowid = ?1");
        let mut stmt = conn.prepare(&sql)?;

        for (rowid, base_score) in rrf_scores {
            let Some(mut record) = stmt
                .query_row(params![rowid], |r| row_to_graph_record(r, base_score))
                .optional()?
            else {
                continue;
            };
            let hit = &mut record.hit;

            if hit.status == "pinned" {
                hit.score += 0.015;
            }
            if let Ok(ts) = chrono::DateTime::parse_from_rfc3339(&hit.updated_at) {
                let age_days =
                    (Utc::now() - ts.with_timezone(&Utc)).num_hours().max(0) as f64 / 24.0;
                hit.score += 0.005 * (-age_days / 30.0).exp();
            }
            matches.push(record);
        }

        let sort_by_recall = filter.sort.as_deref() == Some("most_recalled");
        matches.sort_by(|a, b| {
            let (a, b) = (&a.hit, &b.hit);
            let recall_order = if sort_by_recall {
                b.recall_count.cmp(&a.recall_count)
            } else {
                std::cmp::Ordering::Equal
            };
            recall_order
                .then_with(|| b.score.total_cmp(&a.score))
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(matches)
    }

    pub fn memory_timeline(
        &self,
        anchor_id: &str,
        before: usize,
        after: usize,
    ) -> Result<Vec<MemoryHit>> {
        let before = before.clamp(0, 20);
        let after = after.clamp(0, 20);
        let conn = self.conn.lock().unwrap();
        memory_timeline_locked(&conn, anchor_id, before, after)
    }

    pub fn memory_context(&self, memory_id: &str) -> Result<Option<MemoryContextResponse>> {
        let conn = self.conn.lock().unwrap();
        let mem_sql = format!("{MEMORY_SELECT} WHERE m.id = ?1 AND m.status != 'deleted'");
        let Some(memory) = conn
            .query_row(&mem_sql, params![memory_id], row_to_memory)
            .optional()?
        else {
            return Ok(None);
        };

        let timeline = memory_timeline_locked(&conn, memory_id, 5, 5)?;
        let lineage = memory_lineage_locked(&conn, &memory)?;

        let candidate_filter = SearchFilter {
            project_id: memory.project_id.clone(),
            ..Default::default()
        };
        let mut records = load_graph_records_locked(&conn, &candidate_filter, true, 160)?;
        let mut seen_ids: HashSet<String> = records.iter().map(|r| r.hit.id.clone()).collect();
        let extra_ids: Vec<String> = std::iter::once(memory.id.clone())
            .chain(lineage.iter().map(|h| h.id.clone()))
            .filter(|id| seen_ids.insert(id.clone()))
            .collect();
        if !extra_ids.is_empty() {
            let extra_sql =
                format!("{GRAPH_NODE_SELECT} WHERE m.id = ?1 AND m.status != 'deleted'");
            let mut stmt = conn.prepare(&extra_sql)?;
            for id in extra_ids {
                if let Some(rec) = stmt
                    .query_row(params![id], |row| row_to_graph_record(row, 1.0))
                    .optional()?
                {
                    records.push(rec);
                }
            }
        }

        let by_id: HashMap<String, MemoryHit> = records
            .iter()
            .map(|r| (r.hit.id.clone(), r.hit.clone()))
            .collect();
        let anchor_idx = records
            .iter()
            .position(|r| r.hit.id == memory_id)
            .unwrap_or(0);
        let edges = compute_edges_for_focal_locked(&conn, &records, anchor_idx);
        let mut neighbors = Vec::new();
        for edge in edges {
            if edge.source != memory_id && edge.target != memory_id {
                continue;
            }
            let (other_id, direction) = if edge.source == memory_id {
                let dir = if edge.kind == "supersedes" {
                    "outgoing"
                } else {
                    "undirected"
                };
                (&edge.target, dir)
            } else {
                let dir = if edge.kind == "supersedes" {
                    "incoming"
                } else {
                    "undirected"
                };
                (&edge.source, dir)
            };
            if let Some(other) = by_id.get(other_id) {
                neighbors.push(NeighborLink {
                    memory: other.clone(),
                    edge_kind: edge.kind,
                    weight: edge.weight,
                    label: edge.label,
                    direction: direction.to_string(),
                });
            }
        }
        neighbors.sort_by(|a, b| {
            b.weight
                .partial_cmp(&a.weight)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.memory.updated_at.cmp(&a.memory.updated_at))
        });
        neighbors.truncate(24);

        Ok(Some(MemoryContextResponse {
            memory,
            timeline,
            lineage,
            neighbors,
        }))
    }

    pub fn build_memory_graph(
        &self,
        filter: &SearchFilter,
        limit: usize,
        query_embedding: Option<&[f32]>,
    ) -> Result<MemoryGraphResponse> {
        let limit = limit.clamp(1, 250);
        let query = filter.query.as_deref().unwrap_or("").trim();
        let conn = self.conn.lock().unwrap();
        let (records, total) = if query.is_empty() {
            let include_inactive = filter.include_inactive.unwrap_or(false);
            let records = load_graph_records_locked(&conn, filter, include_inactive, limit)?;
            let total = if records.len() == limit {
                count_filtered_memories_locked(&conn, filter, include_inactive)?
            } else {
                records.len()
            };
            (records, total)
        } else {
            let mut records = Self::ranked_memory_matches(&conn, filter, query, query_embedding)?;
            let total = records.len();
            records.truncate(limit);
            (records, total)
        };
        let edges = compute_edges_for_nodes_locked(&conn, &records);

        let mut degrees: HashMap<&str, usize> = HashMap::new();
        for edge in &edges {
            *degrees.entry(edge.source.as_str()).or_insert(0) += 1;
            *degrees.entry(edge.target.as_str()).or_insert(0) += 1;
        }

        let nodes = records
            .into_iter()
            .map(|r| {
                let h = r.hit;
                let degree = degrees.get(h.id.as_str()).copied().unwrap_or(0);
                GraphNode {
                    id: h.id,
                    title: h.title,
                    summary: h.summary,
                    scope: h.scope,
                    project_id: h.project_id,
                    project_name: h.project_name,
                    source_client: h.source_client,
                    memory_type: h.memory_type,
                    status: h.status,
                    files: h.files,
                    tags: h.tags,
                    session_id: h.session_id,
                    superseded_by: h.superseded_by,
                    recall_count: h.recall_count,
                    updated_at: h.updated_at,
                    degree,
                }
            })
            .collect();

        Ok(MemoryGraphResponse {
            nodes,
            edges,
            total,
        })
    }

    /// Builds an ultra-lean (~300-500 token) SessionStart briefing shared across all clients.
    pub fn build_session_briefing(
        &self,
        project_id: Option<&str>,
        token_budget: usize,
    ) -> Result<(String, usize)> {
        let (detail, _) = self.build_session_briefing_detailed(project_id, token_budget)?;
        Ok((detail.briefing, detail.memory_count))
    }

    pub fn build_session_briefing_detailed(
        &self,
        project_id: Option<&str>,
        token_budget: usize,
    ) -> Result<(ContextPreviewDetailed, Vec<String>)> {
        let conn = self.conn.lock().unwrap();
        let (detail, ids, _) = build_briefing_locked(&conn, project_id, token_budget, &[])?;
        Ok((detail, ids))
    }

    pub fn build_session_briefing_for_start(
        &self,
        project_id: &str,
        session_id: &str,
        token_budget: usize,
        include_handoff: bool,
    ) -> Result<(ContextPreviewDetailed, Vec<String>, Vec<HandoffSession>)> {
        let conn = self.conn.lock().unwrap();
        let handoffs = if include_handoff {
            query_handoff_sessions_locked(&conn, project_id, session_id)?
        } else {
            Vec::new()
        };
        build_briefing_locked(&conn, Some(project_id), token_budget, &handoffs)
    }

    pub fn memories_missing_embeddings(
        &self,
        limit: usize,
        exclude_local_only: bool,
    ) -> Result<Vec<(String, Option<String>, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT m.id, m.project_id, m.title || '\n' || m.summary || '\n' || m.content
             FROM memories m
             LEFT JOIN memories_vec v ON v.memory_rowid = m.rowid
             LEFT JOIN projects p ON p.id = m.project_id
             WHERE v.memory_rowid IS NULL
               AND m.status IN ('active', 'pinned')
               AND (?2 = 0 OR COALESCE(p.privacy_mode, 'full') != 'local_only')
             ORDER BY m.updated_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64, exclude_local_only as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn count_missing_embeddings(&self, exclude_local_only: bool) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn.query_row(
            "SELECT COUNT(*)
             FROM memories m
             LEFT JOIN memories_vec v ON v.memory_rowid = m.rowid
             LEFT JOIN projects p ON p.id = m.project_id
             WHERE v.memory_rowid IS NULL
               AND m.status IN ('active', 'pinned')
               AND (?1 = 0 OR COALESCE(p.privacy_mode, 'full') != 'local_only')",
            params![exclude_local_only as i64],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    pub fn vacuum_backup_to(&self, dest: &Path) -> Result<u64> {
        if dest.exists() {
            anyhow::bail!("Backup target already exists: {}", dest.display());
        }
        if let Some(parent) = dest.parent() {
            let need_create = !parent.as_os_str().is_empty() && !parent.exists();
            ensure_parent_dir(dest)?;
            #[cfg(unix)]
            if need_create {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        let conn = self.conn.lock().unwrap();
        conn.execute("VACUUM INTO ?1", params![dest.to_string_lossy()])?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dest, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(std::fs::metadata(dest)?.len())
    }

    /// Runs a closure with exclusive access to the underlying SQLite connection.
    /// The closure MUST NOT call any `&MemoryDb` methods (non-reentrant mutex).
    pub(crate) fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = self.conn.lock().unwrap();
        f(&conn)
    }

    // --- Usage Ledger & Budget ---

    #[allow(clippy::too_many_arguments)]
    pub fn record_usage(
        &self,
        provider: &str,
        model: &str,
        operation: &str,
        input_tokens: i64,
        output_tokens: i64,
        estimated_cost_usd: f64,
        session_id: Option<&str>,
        status: &str,
        error_message: Option<&str>,
    ) -> Result<UsageEntry> {
        let conn = self.conn.lock().unwrap();
        let id = format!("usg_{}", Uuid::now_v7().simple());
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO usage_ledger(id, provider, model, operation, input_tokens, output_tokens, estimated_cost_usd, session_id, status, error_message, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                id,
                provider,
                model,
                operation,
                input_tokens,
                output_tokens,
                estimated_cost_usd,
                session_id,
                status,
                error_message,
                now
            ],
        )?;
        Ok(UsageEntry {
            id,
            provider: provider.to_string(),
            model: model.to_string(),
            operation: operation.to_string(),
            input_tokens,
            output_tokens,
            estimated_cost_usd,
            session_id: session_id.map(ToOwned::to_owned),
            status: status.to_string(),
            error_message: error_message.map(ToOwned::to_owned),
            created_at: now,
        })
    }

    pub fn recent_usage(&self, limit: usize) -> Result<Vec<UsageEntry>> {
        self.recent_usage_paged(limit, 0)
            .map(|(entries, _)| entries)
    }

    pub fn recent_usage_paged(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<UsageEntry>, usize)> {
        let limit = limit.clamp(1, 200) as i64;
        let offset = offset as i64;
        let conn = self.conn.lock().unwrap();
        let total: i64 = conn.query_row("SELECT COUNT(*) FROM usage_ledger", [], |r| r.get(0))?;
        let mut stmt = conn.prepare(
            "SELECT id, provider, model, operation, input_tokens, output_tokens, estimated_cost_usd, session_id, status, error_message, created_at
             FROM usage_ledger ORDER BY created_at DESC LIMIT ?1 OFFSET ?2",
        )?;
        let rows = stmt.query_map(params![limit, offset], |r| {
            Ok(UsageEntry {
                id: r.get(0)?,
                provider: r.get(1)?,
                model: r.get(2)?,
                operation: r.get(3)?,
                input_tokens: r.get(4)?,
                output_tokens: r.get(5)?,
                estimated_cost_usd: r.get(6)?,
                session_id: r.get(7)?,
                status: r.get(8)?,
                error_message: r.get(9)?,
                created_at: r.get(10)?,
            })
        })?;
        Ok((rows.filter_map(Result::ok).collect(), total.max(0) as usize))
    }

    pub fn usage_summary(
        &self,
        settings: &Settings,
        embedding_status: String,
    ) -> Result<UsageSummary> {
        struct UsageAggregates {
            in_tok: i64,
            out_tok: i64,
            cost: f64,
            calls: i64,
            blocked: i64,
            tokens_30d: i64,
            cost_30d: f64,
            calls_30d: i64,
            all_in_tok: i64,
            all_out_tok: i64,
            all_cost: f64,
            all_calls: i64,
            first_usage_at: Option<String>,
        }

        let conn = self.conn.lock().unwrap();
        let today = Utc::now().date_naive();
        let start = format!("{today}T00:00:00");
        let end = format!("{}T00:00:00", today + chrono::Duration::days(1));
        let start_30d = format!("{}T00:00:00", today - chrono::Duration::days(29));
        let agg = conn.query_row(
            "SELECT
                COALESCE(SUM(CASE WHEN created_at >= ?1 AND created_at < ?2 THEN input_tokens ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN created_at >= ?1 AND created_at < ?2 THEN output_tokens ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN created_at >= ?1 AND created_at < ?2 THEN estimated_cost_usd ELSE 0.0 END), 0.0),
                COALESCE(SUM(CASE WHEN created_at >= ?1 AND created_at < ?2 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN created_at >= ?1 AND created_at < ?2 AND status = 'budget_blocked' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN created_at >= ?3 THEN input_tokens + output_tokens ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN created_at >= ?3 THEN estimated_cost_usd ELSE 0.0 END), 0.0),
                COALESCE(SUM(CASE WHEN created_at >= ?3 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(input_tokens), 0),
                COALESCE(SUM(output_tokens), 0),
                COALESCE(SUM(estimated_cost_usd), 0.0),
                COUNT(*),
                MIN(created_at)
             FROM usage_ledger",
            params![start, end, start_30d],
            |r| {
                Ok(UsageAggregates {
                    in_tok: r.get(0)?,
                    out_tok: r.get(1)?,
                    cost: r.get(2)?,
                    calls: r.get(3)?,
                    blocked: r.get(4)?,
                    tokens_30d: r.get(5)?,
                    cost_30d: r.get(6)?,
                    calls_30d: r.get(7)?,
                    all_in_tok: r.get(8)?,
                    all_out_tok: r.get(9)?,
                    all_cost: r.get(10)?,
                    all_calls: r.get(11)?,
                    first_usage_at: r.get(12)?,
                })
            },
        )?;
        let UsageAggregates {
            in_tok,
            out_tok,
            cost,
            calls,
            blocked,
            tokens_30d,
            cost_30d,
            calls_30d,
            all_in_tok,
            all_out_tok,
            all_cost,
            all_calls,
            first_usage_at,
        } = agg;
        let total_memories: i64 = conn.query_row(
            "SELECT COUNT(*) FROM memories WHERE status IN ('active','pinned')",
            [],
            |r| r.get(0),
        )?;
        let total_projects: i64 =
            conn.query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))?;
        let pending_raw_events: i64 = conn.query_row(
            "SELECT COUNT(*) FROM raw_events WHERE distilled = 0",
            [],
            |r| r.get(0),
        )?;
        let total_recalls: i64 = conn.query_row(
            "SELECT COALESCE(SUM(recall_count), 0) FROM memory_recall_stats",
            [],
            |r| r.get(0),
        )?;
        let active_sessions: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sessions
             WHERE ended_at IS NULL AND status != 'ended' AND last_turn_at >= ?1",
            params![active_cutoff()],
            |r| r.get(0),
        )?;

        let total_tokens = in_tok + out_tok;
        let budget_exhausted = (settings.daily_token_cap > 0
            && total_tokens >= settings.daily_token_cap)
            || (settings.daily_cost_cap_usd > 0.0 && cost >= settings.daily_cost_cap_usd);

        Ok(UsageSummary {
            today_input_tokens: in_tok,
            today_output_tokens: out_tok,
            today_total_tokens: total_tokens,
            today_cost_usd: cost,
            today_calls: calls,
            today_blocked: blocked,
            last_30d_total_tokens: tokens_30d,
            last_30d_cost_usd: cost_30d,
            last_30d_calls: calls_30d,
            all_time_input_tokens: all_in_tok,
            all_time_output_tokens: all_out_tok,
            all_time_total_tokens: all_in_tok + all_out_tok,
            all_time_cost_usd: all_cost,
            all_time_calls: all_calls,
            first_usage_at,
            total_memories,
            total_projects,
            pending_raw_events,
            total_recalls,
            active_sessions,
            daily_token_cap: settings.daily_token_cap,
            daily_cost_cap_usd: settings.daily_cost_cap_usd,
            budget_exhausted,
            active_provider: settings.provider.clone(),
            active_model: settings.model.clone(),
            embedding_status,
        })
    }

    // --- Client Connections Heartbeat ---

    pub fn touch_client_activity(&self, client_id: &str, is_event: bool) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        let norm = normalize_client(Some(client_id));
        let display = match norm.as_str() {
            "claude-code" => "Claude Code",
            "codex" => "Codex CLI & App",
            "antigravity" => "Antigravity",
            "opencode" => "OpenCode",
            // `mcp` and `ui` are not Clients, so they get no connection row.
            _ => return Ok(()),
        };
        conn.execute(
            "INSERT INTO client_connections(client_id, display_name, detected, connected, last_heartbeat_at, last_event_at, updated_at)
             VALUES (?1, ?2, 1, 1, ?3, CASE WHEN ?4 THEN ?3 ELSE NULL END, ?3)
             ON CONFLICT(client_id) DO UPDATE SET
                last_heartbeat_at = excluded.last_heartbeat_at,
                last_event_at = CASE WHEN ?4 THEN excluded.last_heartbeat_at ELSE client_connections.last_event_at END,
                updated_at = excluded.updated_at",
            params![norm, display, now, is_event],
        )?;
        Ok(())
    }

    pub fn save_client_connection(&self, c: &ClientConnection) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        let paths_json = serde_json::to_string(&c.config_paths)?;
        conn.execute(
            "INSERT INTO client_connections(client_id, display_name, detected, connected, needs_manual_step, manual_step_hint, config_paths_json, config_backup_path, last_heartbeat_at, last_event_at, status_note, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(client_id) DO UPDATE SET
                display_name = excluded.display_name,
                detected = excluded.detected,
                connected = excluded.connected,
                needs_manual_step = excluded.needs_manual_step,
                manual_step_hint = excluded.manual_step_hint,
                config_paths_json = excluded.config_paths_json,
                config_backup_path = COALESCE(excluded.config_backup_path, client_connections.config_backup_path),
                last_heartbeat_at = COALESCE(client_connections.last_heartbeat_at, excluded.last_heartbeat_at),
                last_event_at = COALESCE(client_connections.last_event_at, excluded.last_event_at),
                status_note = excluded.status_note,
                updated_at = excluded.updated_at
             -- Viewing Connections must not write unless the inspected state changed.
             WHERE client_connections.display_name IS NOT excluded.display_name
                OR client_connections.detected IS NOT excluded.detected
                OR client_connections.connected IS NOT excluded.connected
                OR client_connections.needs_manual_step IS NOT excluded.needs_manual_step
                OR client_connections.manual_step_hint IS NOT excluded.manual_step_hint
                OR client_connections.config_paths_json IS NOT excluded.config_paths_json
                OR client_connections.status_note IS NOT excluded.status_note
                OR (excluded.config_backup_path IS NOT NULL
                    AND client_connections.config_backup_path IS NOT excluded.config_backup_path)
                OR (client_connections.last_heartbeat_at IS NULL AND excluded.last_heartbeat_at IS NOT NULL)
                OR (client_connections.last_event_at IS NULL AND excluded.last_event_at IS NOT NULL)",
            params![
                c.client_id,
                c.display_name,
                c.detected as i64,
                c.connected as i64,
                c.needs_manual_step as i64,
                c.manual_step_hint,
                paths_json,
                c.config_backup_path,
                c.last_heartbeat_at,
                c.last_event_at,
                c.status_note,
                now
            ],
        )?;
        Ok(())
    }

    pub fn get_client_heartbeats(&self) -> Result<ClientHeartbeatMap> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT client_id, last_heartbeat_at, last_event_at, config_backup_path FROM client_connections",
        )?;
        let mut map = HashMap::new();
        for row in stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })?
            .filter_map(Result::ok)
        {
            map.insert(row.0, (row.1, row.2, row.3));
        }
        Ok(map)
    }
}

const MEMORY_SELECT: &str = "
    SELECT m.id, m.scope, m.project_id, p.name, m.session_id, m.source_client,
           m.memory_type, m.title, m.summary, m.content, m.files_json, m.tags_json,
           m.status, m.superseded_by, m.created_at, m.updated_at,
           COALESCE(rs.recall_count, 0), rs.last_recalled_at, COALESCE(rs.clients_json, '[]')
    FROM memories m
    LEFT JOIN projects p ON p.id = m.project_id
    LEFT JOIN memory_recall_stats rs ON rs.memory_id = m.id
";

const MEMORY_HIT_SELECT: &str = "
    SELECT m.id, m.scope, m.project_id, p.name, m.session_id, m.source_client,
           m.memory_type, m.title, m.summary, m.status, m.files_json, m.tags_json,
           m.superseded_by, m.updated_at,
           COALESCE(rs.recall_count, 0), rs.last_recalled_at, COALESCE(rs.clients_json, '[]')
    FROM memories m
    LEFT JOIN projects p ON p.id = m.project_id
    LEFT JOIN memory_recall_stats rs ON rs.memory_id = m.id
";

const GRAPH_NODE_SELECT: &str = "
    SELECT m.rowid, m.created_at,
           m.id, m.scope, m.project_id, p.name, m.session_id, m.source_client,
           m.memory_type, m.title, m.summary, m.status, m.files_json, m.tags_json,
           m.superseded_by, m.updated_at,
           COALESCE(rs.recall_count, 0), rs.last_recalled_at, COALESCE(rs.clients_json, '[]')
    FROM memories m
    LEFT JOIN projects p ON p.id = m.project_id
    LEFT JOIN memory_recall_stats rs ON rs.memory_id = m.id
";

struct GraphNodeRecord {
    rowid: i64,
    created_at: String,
    hit: MemoryHit,
}

pub(crate) fn memory_to_hit(m: &Memory, score: f64) -> MemoryHit {
    MemoryHit {
        id: m.id.clone(),
        scope: m.scope.clone(),
        project_id: m.project_id.clone(),
        project_name: m.project_name.clone(),
        session_id: m.session_id.clone(),
        source_client: m.source_client.clone(),
        memory_type: m.memory_type.clone(),
        title: m.title.clone(),
        summary: m.summary.clone(),
        status: m.status.clone(),
        files: m.files.clone(),
        tags: m.tags.clone(),
        superseded_by: m.superseded_by.clone(),
        recall_count: m.recall_count,
        last_recalled_at: m.last_recalled_at.clone(),
        last_recalled_clients: m.last_recalled_clients.clone(),
        updated_at: m.updated_at.clone(),
        score,
    }
}

fn row_to_memory_hit_offset(
    r: &rusqlite::Row<'_>,
    offset: usize,
    score: f64,
) -> rusqlite::Result<MemoryHit> {
    let files_json: String = r.get(offset + 10)?;
    let tags_json: String = r.get(offset + 11)?;
    let clients_json: String = r.get(offset + 16)?;
    Ok(MemoryHit {
        id: r.get(offset)?,
        scope: r.get(offset + 1)?,
        project_id: r.get(offset + 2)?,
        project_name: r.get(offset + 3)?,
        session_id: r.get(offset + 4)?,
        source_client: r.get(offset + 5)?,
        memory_type: r.get(offset + 6)?,
        title: r.get(offset + 7)?,
        summary: r.get(offset + 8)?,
        status: r.get(offset + 9)?,
        files: serde_json::from_str(&files_json).unwrap_or_default(),
        tags: serde_json::from_str(&tags_json).unwrap_or_default(),
        superseded_by: r.get(offset + 12)?,
        updated_at: r.get(offset + 13)?,
        recall_count: r.get(offset + 14)?,
        last_recalled_at: r.get(offset + 15)?,
        last_recalled_clients: serde_json::from_str(&clients_json).unwrap_or_default(),
        score,
    })
}

fn row_to_memory_hit(r: &rusqlite::Row<'_>, score: f64) -> rusqlite::Result<MemoryHit> {
    row_to_memory_hit_offset(r, 0, score)
}

fn row_to_graph_record(r: &rusqlite::Row<'_>, score: f64) -> rusqlite::Result<GraphNodeRecord> {
    Ok(GraphNodeRecord {
        rowid: r.get(0)?,
        created_at: r.get(1)?,
        hit: row_to_memory_hit_offset(r, 2, score)?,
    })
}

const HANDOFF_WINDOW_HOURS: i64 = 12;
const HANDOFF_MAX_SESSIONS: usize = 3;
const HANDOFF_MAX_PROMPTS: usize = 3;
const HANDOFF_PROMPT_MAX_CHARS: usize = 200;

#[derive(Debug, Clone)]
pub struct HandoffSession {
    pub session_id: String,
    pub source_client: String,
    pub host: Option<String>,
    pub last_turn_at: String,
    pub prompts: Vec<String>,
    pub memories: Vec<(String, String)>,
    pub undistilled_count: i64,
}

fn query_handoff_sessions_locked(
    conn: &Connection,
    project_id: &str,
    exclude_session_id: &str,
) -> Result<Vec<HandoffSession>> {
    let cutoff = (Utc::now() - chrono::Duration::hours(HANDOFF_WINDOW_HOURS)).to_rfc3339();
    let mut stmt = conn.prepare(
        "SELECT s.id, s.source_client, s.host, s.last_turn_at,
                (SELECT COUNT(*) FROM raw_events r WHERE r.session_id = s.id AND r.distilled = 0)
         FROM sessions s
         JOIN projects p ON p.id = s.project_id
         WHERE s.project_id = ?1
           AND s.id != ?2
           AND p.privacy_mode NOT IN ('paused', 'private')
           AND s.last_turn_at >= ?3
           AND (
             EXISTS (SELECT 1 FROM raw_events r WHERE r.session_id = s.id AND r.event_type NOT IN ('recall', 'distill_result'))
             OR EXISTS (SELECT 1 FROM memories m WHERE m.session_id = s.id AND m.status IN ('active', 'pinned'))
           )
         ORDER BY s.last_turn_at DESC, s.id DESC
         LIMIT ?4",
    )?;
    let bases: Vec<(String, String, Option<String>, String, i64)> = stmt
        .query_map(
            params![
                project_id,
                exclude_session_id,
                cutoff,
                HANDOFF_MAX_SESSIONS as i64
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?
        .filter_map(Result::ok)
        .collect();

    let mut prompt_stmt = conn.prepare(
        "SELECT payload_json FROM raw_events
         WHERE session_id = ?1 AND event_type = 'prompt'
         ORDER BY created_at DESC, id DESC LIMIT 10",
    )?;
    let mut mem_stmt = conn.prepare(
        "SELECT id, title FROM memories
         WHERE session_id = ?1 AND status IN ('active', 'pinned')
         ORDER BY updated_at DESC LIMIT 5",
    )?;

    let mut out = Vec::with_capacity(bases.len());
    for (session_id, source_client, host, last_turn_at, undistilled_count) in bases {
        let raw_prompts: Vec<String> = prompt_stmt
            .query_map(params![session_id], |r| r.get::<_, String>(0))?
            .filter_map(Result::ok)
            .collect();
        let mut prompts = Vec::new();
        for payload_json in raw_prompts {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&payload_json) else {
                continue;
            };
            let Some(raw) = v.get("prompt").and_then(|p| p.as_str()) else {
                continue;
            };
            let scrubbed = redact_secrets(raw).replace("[PRIVATE]", "");
            let collapsed: String = scrubbed.split_whitespace().collect::<Vec<_>>().join(" ");
            if collapsed.is_empty() {
                continue;
            }
            let snippet = if collapsed.chars().count() > HANDOFF_PROMPT_MAX_CHARS {
                let prefix: String = collapsed
                    .chars()
                    .take(HANDOFF_PROMPT_MAX_CHARS - 3)
                    .collect();
                format!("{prefix}...")
            } else {
                collapsed
            };
            prompts.push(snippet);
            if prompts.len() >= HANDOFF_MAX_PROMPTS {
                break;
            }
        }
        let memories: Vec<(String, String)> = mem_stmt
            .query_map(params![session_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .filter_map(Result::ok)
            .collect();
        out.push(HandoffSession {
            session_id,
            source_client,
            host,
            last_turn_at,
            prompts,
            memories,
            undistilled_count,
        });
    }
    Ok(out)
}

fn build_briefing_locked(
    conn: &Connection,
    project_id: Option<&str>,
    token_budget: usize,
    handoffs: &[HandoffSession],
) -> Result<(ContextPreviewDetailed, Vec<String>, Vec<HandoffSession>)> {
    let max_chars = token_budget.clamp(100, 2_000) * 4;
    let mut seen = HashSet::new();
    let now = Local::now();
    let when = |updated_at: &str| memory_when(updated_at, &now, "this briefing");

    struct CandidateLine {
        item: BriefingItemBreakdown,
        line: String,
    }

    let mut pinned_items = Vec::new();
    let mut global_items = Vec::new();
    let mut project_items = Vec::new();

    // 1. Pinned memories (project + global)
    let mut stmt = conn.prepare(
        "SELECT id, source_client, memory_type, status, title, summary, updated_at
         FROM memories
         WHERE status = 'pinned' AND (scope = 'global' OR project_id = ?1)
         ORDER BY updated_at DESC LIMIT 5",
    )?;
    for row in stmt
        .query_map(params![project_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
            ))
        })?
        .filter_map(Result::ok)
    {
        if seen.insert(row.0.clone()) {
            let line = format!(
                "- [pinned|{}|{}] {} — {} ({}; id:{})",
                row.1,
                row.2,
                row.4,
                row.5,
                when(&row.6),
                row.0
            );
            pinned_items.push(CandidateLine {
                item: BriefingItemBreakdown {
                    id: row.0,
                    title: row.4,
                    source_client: row.1,
                    memory_type: row.2,
                    status: row.3,
                    approx_tokens: (line.len() + 1).div_ceil(4),
                    included: false,
                },
                line,
            });
        }
    }

    // 2. Global user preferences
    let mut stmt = conn.prepare(
        "SELECT id, source_client, memory_type, status, title, summary, updated_at
         FROM memories
         WHERE scope = 'global' AND status = 'active'
         ORDER BY updated_at DESC LIMIT 4",
    )?;
    for row in stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
            ))
        })?
        .filter_map(Result::ok)
    {
        if seen.insert(row.0.clone()) {
            let line = format!(
                "- [{}|{}] {} ({}; id:{})",
                row.1,
                row.2,
                row.4,
                when(&row.6),
                row.0
            );
            global_items.push(CandidateLine {
                item: BriefingItemBreakdown {
                    id: row.0,
                    title: row.4,
                    source_client: row.1,
                    memory_type: row.2,
                    status: row.3,
                    approx_tokens: (line.len() + 1).div_ceil(4),
                    included: false,
                },
                line,
            });
        }
    }

    // 3. Recent cross-client active project memories
    if let Some(pid) = project_id {
        let mut stmt = conn.prepare(
            "SELECT id, source_client, memory_type, status, title, summary, updated_at
             FROM memories
             WHERE project_id = ?1 AND status = 'active'
             ORDER BY updated_at DESC LIMIT 8",
        )?;
        for row in stmt
            .query_map(params![pid], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })?
            .filter_map(Result::ok)
        {
            if seen.insert(row.0.clone()) {
                let line = format!(
                    "- [{}|{}] {}: {} ({}; id:{})",
                    row.1,
                    row.2,
                    row.4,
                    row.5,
                    when(&row.6),
                    row.0
                );
                project_items.push(CandidateLine {
                    item: BriefingItemBreakdown {
                        id: row.0,
                        title: row.4,
                        source_client: row.1,
                        memory_type: row.2,
                        status: row.3,
                        approx_tokens: (line.len() + 1).div_ceil(4),
                        included: false,
                    },
                    line,
                });
            }
        }
    }

    let archive_approx_tokens: usize = conn
        .query_row(
            "SELECT COALESCE(SUM((LENGTH(title) + LENGTH(summary) + LENGTH(content) + 3) / 4), 0)
             FROM memories
             WHERE status IN ('active', 'pinned')
               AND (scope = 'global' OR project_id = ?1)",
            params![project_id],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
        .max(0) as usize;

    let count = pinned_items.len() + global_items.len() + project_items.len() + handoffs.len();
    if count == 0 {
        return Ok((
            ContextPreviewDetailed {
                briefing: String::new(),
                memory_count: 0,
                approx_tokens: 0,
                token_budget,
                archive_approx_tokens,
                sections: Vec::new(),
            },
            Vec::new(),
            Vec::new(),
        ));
    }

    let mut buf = format!(
        "# 0x1-ai-memory (Cross-Agent Briefing)\n{}\nUse `memory_get([id])` for full details or `memory_search(query)` for older context.\n",
        generated_at_line(&now)
    );
    let mut included_handoffs = Vec::new();
    if !handoffs.is_empty() {
        let heading = "\n## Handoff (Recent Other Sessions)\n";
        let mut wrote_heading = false;
        for h in handoffs {
            let via = h
                .host
                .as_deref()
                .map(|host| format!(" via {}", display_host_name(host)))
                .unwrap_or_default();
            let undistilled = format!(
                "{} undistilled {}",
                h.undistilled_count,
                if h.undistilled_count == 1 {
                    "event"
                } else {
                    "events"
                }
            );
            let header_line = format!(
                "- {}{} ({}; {undistilled}):\n",
                display_client_name(&h.source_client),
                via,
                memory_when(&h.last_turn_at, &now, "this briefing"),
            );
            let needed = header_line.len() + if wrote_heading { 0 } else { heading.len() };
            if buf.len() + needed > max_chars {
                break;
            }
            if !wrote_heading {
                buf.push_str(heading);
                wrote_heading = true;
            }
            buf.push_str(&header_line);
            included_handoffs.push(h.clone());
            for p in &h.prompts {
                let pline = format!("  - Prompt: \"{p}\"\n");
                if buf.len() + pline.len() > max_chars {
                    break;
                }
                buf.push_str(&pline);
            }
            if !h.memories.is_empty() {
                let mem_list = h
                    .memories
                    .iter()
                    .map(|(id, title)| format!("{title} (id:{id})"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let mline = format!("  - Memories: {mem_list}\n");
                if buf.len() + mline.len() <= max_chars {
                    buf.push_str(&mline);
                }
            }
        }
    }

    let mut included_ids = Vec::new();
    let mut sections = Vec::new();

    for (kind, label, header, candidates) in [
        ("pinned", "Pinned", "\n## Pinned\n", &mut pinned_items),
        (
            "project",
            "Recent Project Memory",
            "\n## Recent Project Memory (All AI Clients)\n",
            &mut project_items,
        ),
        (
            "global",
            "Global Preferences",
            "\n## Global Preferences\n",
            &mut global_items,
        ),
    ] {
        if candidates.is_empty() {
            continue;
        }
        let mut wrote_header = false;
        let mut section_tokens = 0usize;
        for cand in candidates.iter_mut() {
            let needed = cand.line.len() + 2 + if wrote_header { 0 } else { header.len() };
            if buf.len() + needed > max_chars {
                break;
            }
            if !wrote_header {
                buf.push_str(header);
                wrote_header = true;
            }
            buf.push_str(&cand.line);
            buf.push('\n');
            cand.item.included = true;
            section_tokens += cand.item.approx_tokens;
            included_ids.push(cand.item.id.clone());
        }
        sections.push(BriefingSectionBreakdown {
            kind: kind.to_string(),
            label: label.to_string(),
            tokens: section_tokens,
            items: candidates.iter().map(|c| c.item.clone()).collect(),
        });
    }

    let (briefing, approx_tokens) = if included_ids.is_empty() && included_handoffs.is_empty() {
        (String::new(), 0)
    } else {
        let b = buf.trim().to_string();
        let t = b.len().div_ceil(4);
        (b, t)
    };
    Ok((
        ContextPreviewDetailed {
            briefing,
            memory_count: included_ids.len(),
            approx_tokens,
            token_budget,
            archive_approx_tokens,
            sections,
        },
        included_ids,
        included_handoffs,
    ))
}

/// Rewrites Client names stored before normalization (MCP aliases, User-Agent fallbacks) and
/// drops connection rows that are not Clients, including the removed T3 Code watcher.
fn normalize_legacy_clients(conn: &Connection) -> Result<()> {
    for table in ["memories", "raw_events", "sessions"] {
        let mut stmt = conn.prepare(&format!(
            "SELECT DISTINCT source_client FROM {table}
             WHERE source_client NOT IN ('claude-code', 'codex', 'antigravity', 'opencode', 'mcp', 'ui')"
        ))?;
        let legacy: Vec<String> = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for old in legacy {
            // OR IGNORE keeps an alias session whose canonical twin already exists.
            conn.execute(
                &format!(
                    "UPDATE OR IGNORE {table} SET source_client = ?1 WHERE source_client = ?2"
                ),
                params![normalize_client(Some(&old)), old],
            )?;
        }
    }
    let recall_rows: Vec<(String, String)> = {
        let mut stmt = conn.prepare("SELECT memory_id, clients_json FROM memory_recall_stats")?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    for (memory_id, clients_json) in recall_rows {
        let parsed: Vec<String> = serde_json::from_str(&clients_json).unwrap_or_default();
        let mut seen = HashSet::new();
        let mut normalized = Vec::with_capacity(parsed.len());
        for client in parsed {
            let norm = normalize_client(Some(&client));
            if seen.insert(norm.clone()) {
                normalized.push(norm);
            }
        }
        let updated_json = serde_json::to_string(&normalized)?;
        if updated_json != clients_json {
            conn.execute(
                "UPDATE memory_recall_stats SET clients_json = ?2 WHERE memory_id = ?1",
                params![memory_id, updated_json],
            )?;
        }
    }
    conn.execute_batch(
        "DELETE FROM client_connections WHERE client_id NOT IN ('claude-code', 'codex', 'antigravity', 'opencode');
         DELETE FROM settings WHERE key IN ('t3_watcher_enabled', '_meta:t3_watermark');",
    )?;
    Ok(())
}

/// An unended session is an Active Session when its last activity is within this window.
const ACTIVE_SESSION_MINUTES: i64 = 30;

fn active_cutoff() -> String {
    (Utc::now() - chrono::Duration::minutes(ACTIVE_SESSION_MINUTES)).to_rfc3339()
}

fn has_existing_user_data_locked(conn: &Connection) -> Result<bool> {
    let has_memories: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM memories WHERE status != 'deleted' LIMIT 1)",
        [],
        |r| r.get::<_, i64>(0),
    )? != 0;
    let has_prior_conn: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM client_connections WHERE connected = 1 LIMIT 1)",
        [],
        |r| r.get::<_, i64>(0),
    )? != 0;
    Ok(has_memories || has_prior_conn)
}

fn recent_memory_order(filter: &SearchFilter) -> &'static str {
    if filter.sort.as_deref() == Some("most_recalled") {
        "ORDER BY COALESCE(rs.recall_count, 0) DESC, m.updated_at DESC, m.rowid"
    } else if filter.sort.as_deref() == Some("recent") {
        "ORDER BY m.updated_at DESC, m.rowid"
    } else {
        "ORDER BY (CASE WHEN m.status = 'pinned' THEN 0 ELSE 1 END), m.updated_at DESC, m.rowid"
    }
}

fn list_recent_memories_locked(
    conn: &Connection,
    filter: &SearchFilter,
    include_inactive: bool,
    limit: usize,
    offset: usize,
) -> Result<(Vec<MemoryHit>, usize)> {
    // Keep the page and count in one snapshot when another process writes to SQLite.
    let tx = conn.unchecked_transaction()?;
    let total = count_filtered_memories_locked(&tx, filter, include_inactive)?;
    if offset >= total {
        tx.commit()?;
        return Ok((Vec::new(), total));
    }

    let offset = i64::try_from(offset)?;
    let order = recent_memory_order(filter);
    let sql = format!(
        "{MEMORY_HIT_SELECT} WHERE {MEMORY_FILTER_PREDICATE} {order} LIMIT {limit} OFFSET ?1"
    );
    let hits = {
        let mut stmt = tx.prepare(&sql)?;
        stmt.query_map(
            memory_filter_params(offset, filter, include_inactive),
            |row| row_to_memory_hit(row, 1.0),
        )?
        .filter_map(Result::ok)
        .collect()
    };
    tx.commit()?;
    Ok((hits, total))
}

fn count_filtered_memories_locked(
    conn: &Connection,
    filter: &SearchFilter,
    include_inactive: bool,
) -> Result<usize> {
    let sql = format!("SELECT COUNT(*) FROM memories m WHERE {MEMORY_FILTER_PREDICATE}");
    let total: i64 = conn.query_row(
        &sql,
        memory_filter_params(rusqlite::types::Null, filter, include_inactive),
        |row| row.get(0),
    )?;
    Ok(usize::try_from(total)?)
}

// ?1 is reserved for the search input, row limit, or page offset.
const MEMORY_FILTER_PREDICATE: &str = "
    m.status != 'deleted'
    AND (?2 OR m.status IN ('active', 'pinned'))
    AND (?3 IS NULL OR m.project_id = ?3 OR m.scope = 'global')
    AND (?4 IS NULL OR m.scope = ?4)
    AND (?5 IS NULL OR m.memory_type = ?5)
    AND (?6 IS NULL OR m.source_client = ?6)
    AND (?7 IS NULL OR EXISTS (
        SELECT 1 FROM json_each(CASE WHEN json_valid(m.tags_json) THEN m.tags_json END)
        WHERE typeof(key) = 'integer' AND type = 'text' AND lower(value) = lower(?7)
    ))
    AND (?8 IS NULL OR EXISTS (
        SELECT 1 FROM json_each(CASE WHEN json_valid(m.files_json) THEN m.files_json END)
        WHERE typeof(key) = 'integer' AND type = 'text' AND instr(lower(value), lower(?8)) > 0
    ))
    AND (NOT ?9 OR NOT EXISTS (
        SELECT 1 FROM memory_recall_stats WHERE memory_id = m.id AND recall_count > 0
    ))
";

fn memory_filter_params<'a>(
    first: impl rusqlite::ToSql + 'a,
    filter: &'a SearchFilter,
    include_inactive: bool,
) -> impl rusqlite::Params + 'a {
    (
        first,
        include_inactive,
        filter.project_id.as_deref().filter(|s| !s.is_empty()),
        filter.scope.as_deref().filter(|s| !s.is_empty()),
        filter.memory_type.as_deref().filter(|s| !s.is_empty()),
        filter
            .source_client
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(normalize_client_id),
        filter
            .tag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        filter
            .file
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        filter.sort.as_deref() == Some("never_recalled"),
    )
}

fn memory_timeline_locked(
    conn: &Connection,
    anchor_id: &str,
    before: usize,
    after: usize,
) -> Result<Vec<MemoryHit>> {
    let anchor: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT created_at, project_id FROM memories WHERE id = ?1 AND status != 'deleted'",
            params![anchor_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    let Some((anchor_time, project_id)) = anchor else {
        return Ok(Vec::new());
    };

    let mut older = query_timeline_side(conn, project_id.as_deref(), &anchor_time, true, before)?;
    older.reverse();
    let anchor_sql = format!("{MEMORY_SELECT} WHERE m.id = ?1 AND m.status != 'deleted'");
    let anchor_mem = conn
        .query_row(&anchor_sql, params![anchor_id], row_to_memory)
        .optional()?;
    let newer = query_timeline_side(conn, project_id.as_deref(), &anchor_time, false, after)?;

    let mut out = older;
    if let Some(m) = anchor_mem {
        out.push(memory_to_hit(&m, 1.0));
    }
    out.extend(newer);
    Ok(out)
}

fn memory_lineage_locked(conn: &Connection, anchor: &Memory) -> Result<Vec<MemoryHit>> {
    let mut visited = HashSet::new();
    visited.insert(anchor.id.clone());

    let mut prev_chain = Vec::new();
    let prev_sql = format!(
        "{MEMORY_HIT_SELECT} WHERE m.superseded_by = ?1 AND m.status != 'deleted' ORDER BY m.created_at DESC LIMIT 1"
    );
    let mut prev_stmt = conn.prepare(&prev_sql)?;
    let mut cursor = anchor.id.clone();
    for _ in 0..20 {
        let Some(prev) = prev_stmt
            .query_row(params![cursor], |r| row_to_memory_hit(r, 1.0))
            .optional()?
        else {
            break;
        };
        if !visited.insert(prev.id.clone()) {
            break;
        }
        cursor = prev.id.clone();
        prev_chain.push(prev);
    }
    prev_chain.reverse();

    let mut next_chain = Vec::new();
    let next_sql = format!("{MEMORY_HIT_SELECT} WHERE m.id = ?1 AND m.status != 'deleted'");
    let mut next_stmt = conn.prepare(&next_sql)?;
    let mut next_cursor = anchor.superseded_by.clone();
    for _ in 0..20 {
        let Some(next_id) = next_cursor else {
            break;
        };
        if !visited.insert(next_id.clone()) {
            break;
        }
        let Some(next) = next_stmt
            .query_row(params![next_id], |r| row_to_memory_hit(r, 1.0))
            .optional()?
        else {
            break;
        };
        next_cursor = next.superseded_by.clone();
        next_chain.push(next);
    }

    let mut lineage = prev_chain;
    lineage.push(memory_to_hit(anchor, 1.0));
    lineage.extend(next_chain);
    Ok(lineage)
}

fn load_graph_records_locked(
    conn: &Connection,
    filter: &SearchFilter,
    include_inactive: bool,
    limit: usize,
) -> Result<Vec<GraphNodeRecord>> {
    let order = recent_memory_order(filter);
    let sql = format!("{GRAPH_NODE_SELECT} WHERE {MEMORY_FILTER_PREDICATE} {order} LIMIT ?1");
    let mut stmt = conn.prepare(&sql)?;
    let records = stmt
        .query_map(
            memory_filter_params(limit as i64, filter, include_inactive),
            |row| row_to_graph_record(row, 1.0),
        )?
        .collect::<rusqlite::Result<_>>()?;
    Ok(records)
}

fn compute_edges_for_nodes_locked(
    conn: &Connection,
    records: &[GraphNodeRecord],
) -> Vec<GraphEdge> {
    if records.len() < 2 {
        return Vec::new();
    }
    let idx_by_id: HashMap<&str, usize> = records
        .iter()
        .enumerate()
        .map(|(i, r)| (r.hit.id.as_str(), i))
        .collect();
    let mut edges = Vec::new();
    let mut seen_undirected: HashSet<(usize, usize, &'static str)> = HashSet::new();

    // 1. Directed supersession edges (older memory -> superseding memory)
    for r in records {
        if let Some(target_id) = r.hit.superseded_by.as_deref()
            && idx_by_id.contains_key(target_id)
            && target_id != r.hit.id
        {
            edges.push(GraphEdge {
                source: r.hit.id.clone(),
                target: target_id.to_string(),
                kind: "supersedes".into(),
                weight: 1.0,
                label: "superseded by".into(),
            });
        }
    }

    // 2. Shared files (hub-damped)
    let mut by_file: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, r) in records.iter().enumerate() {
        let mut unique_files = HashSet::new();
        for f in &r.hit.files {
            let norm = f
                .trim()
                .to_ascii_lowercase()
                .trim_start_matches("./")
                .to_string();
            if !norm.is_empty() && unique_files.insert(norm.clone()) {
                by_file.entry(norm).or_default().push(i);
            }
        }
    }
    let mut shared_files_by_pair: HashMap<(usize, usize), Vec<String>> = HashMap::new();
    for (path, mut idxs) in by_file {
        if idxs.len() < 2 {
            continue;
        }
        if (records.len() >= 8 && idxs.len() * 10 > records.len() * 3) || idxs.len() > 12 {
            continue;
        }
        idxs.truncate(6);
        let base = path.rsplit(['/', '\\']).next().unwrap_or(&path).to_string();
        for a in 0..idxs.len() {
            for b in (a + 1)..idxs.len() {
                let (u, v) = if idxs[a] < idxs[b] {
                    (idxs[a], idxs[b])
                } else {
                    (idxs[b], idxs[a])
                };
                shared_files_by_pair
                    .entry((u, v))
                    .or_default()
                    .push(base.clone());
            }
        }
    }
    for ((u, v), files) in shared_files_by_pair {
        if seen_undirected.insert((u, v, "same_file")) {
            let count = files.len();
            let label = if count == 1 {
                files[0].clone()
            } else {
                format!("{count} shared files")
            };
            edges.push(GraphEdge {
                source: records[u].hit.id.clone(),
                target: records[v].hit.id.clone(),
                kind: "same_file".into(),
                weight: 0.85 + 0.04 * (count.min(3) as f64),
                label,
            });
        }
    }

    // 3. Same session chronological chain
    let mut by_session: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, r) in records.iter().enumerate() {
        if let Some(sid) = r.hit.session_id.as_deref().filter(|s| !s.is_empty()) {
            by_session.entry(sid).or_default().push(i);
        }
    }
    for (_, mut idxs) in by_session {
        if idxs.len() < 2 {
            continue;
        }
        idxs.sort_by(|&a, &b| {
            records[a]
                .created_at
                .cmp(&records[b].created_at)
                .then_with(|| records[a].hit.id.cmp(&records[b].hit.id))
        });
        for pair in idxs.windows(2) {
            let (u, v) = if pair[0] < pair[1] {
                (pair[0], pair[1])
            } else {
                (pair[1], pair[0])
            };
            if seen_undirected.insert((u, v, "same_session")) {
                edges.push(GraphEdge {
                    source: records[u].hit.id.clone(),
                    target: records[v].hit.id.clone(),
                    kind: "same_session".into(),
                    weight: 0.75,
                    label: "same session".into(),
                });
            }
        }
    }

    // 4. Shared tags (hub-damped)
    {
        let mut by_tag: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, r) in records.iter().enumerate() {
            let mut unique_tags = HashSet::new();
            for t in &r.hit.tags {
                let norm = t.trim().to_ascii_lowercase();
                if !norm.is_empty() && unique_tags.insert(norm.clone()) {
                    by_tag.entry(norm).or_default().push(i);
                }
            }
        }
        let mut shared_tags_by_pair: HashMap<(usize, usize), Vec<String>> = HashMap::new();
        for (tag, mut idxs) in by_tag {
            if idxs.len() < 2 {
                continue;
            }
            if (records.len() >= 8 && idxs.len() * 100 > records.len() * 35) || idxs.len() > 15 {
                continue;
            }
            idxs.truncate(8);
            for a in 0..idxs.len() {
                for b in (a + 1)..idxs.len() {
                    let (u, v) = if idxs[a] < idxs[b] {
                        (idxs[a], idxs[b])
                    } else {
                        (idxs[b], idxs[a])
                    };
                    shared_tags_by_pair
                        .entry((u, v))
                        .or_default()
                        .push(tag.clone());
                }
            }
        }
        let min_shared = if records.len() > 30 { 2 } else { 1 };
        for ((u, v), tags) in shared_tags_by_pair {
            if tags.len() < min_shared {
                continue;
            }
            if seen_undirected.insert((u, v, "shared_tag")) {
                let label = tags.iter().take(2).cloned().collect::<Vec<_>>().join(", ");
                edges.push(GraphEdge {
                    source: records[u].hit.id.clone(),
                    target: records[v].hit.id.clone(),
                    kind: "shared_tag".into(),
                    weight: 0.5 + 0.05 * (tags.len().min(4) as f64),
                    label,
                });
            }
        }
    }

    // 5. Top-3 cosine semantic neighbors from memories_vec (batch loaded + upper-triangle pass)
    let vecs = load_node_vectors_locked(conn, records);
    let mut cands_per_node: Vec<Vec<(usize, f64)>> = vec![Vec::new(); records.len()];
    for i in 0..records.len() {
        let Some(ref va) = vecs[i] else {
            continue;
        };
        for j in (i + 1)..records.len() {
            let Some(ref vb) = vecs[j] else {
                continue;
            };
            let same_context = records[i].hit.project_id == records[j].hit.project_id
                || records[i].hit.scope == "global"
                || records[j].hit.scope == "global";
            let min_sim = if same_context { 0.72 } else { 0.80 };
            let sim = cosine_similarity(va, vb);
            if sim >= min_sim {
                cands_per_node[i].push((j, sim));
                cands_per_node[j].push((i, sim));
            }
        }
    }
    let mut semantic_best: HashMap<(usize, usize), f64> = HashMap::new();
    for (i, cands) in cands_per_node.iter_mut().enumerate() {
        cands.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        for &(j, sim) in cands.iter().take(3) {
            let pair = if i < j { (i, j) } else { (j, i) };
            let entry = semantic_best.entry(pair).or_insert(0.0);
            if sim > *entry {
                *entry = sim;
            }
        }
    }
    for ((u, v), sim) in semantic_best {
        if seen_undirected.insert((u, v, "semantic_similar")) {
            let pct = (sim * 100.0).round() as i32;
            edges.push(GraphEdge {
                source: records[u].hit.id.clone(),
                target: records[v].hit.id.clone(),
                kind: "semantic_similar".into(),
                weight: sim,
                label: format!("{pct}% semantic"),
            });
        }
    }

    edges
}

/// Computes edges touching a single focal node in O(N) instead of O(N^2) all-pairs.
fn compute_edges_for_focal_locked(
    conn: &Connection,
    records: &[GraphNodeRecord],
    anchor_idx: usize,
) -> Vec<GraphEdge> {
    let Some(anchor) = records.get(anchor_idx) else {
        return Vec::new();
    };
    if records.len() < 2 {
        return Vec::new();
    }
    let anchor_id = anchor.hit.id.as_str();
    let idx_by_id: HashMap<&str, usize> = records
        .iter()
        .enumerate()
        .map(|(i, r)| (r.hit.id.as_str(), i))
        .collect();
    let mut edges = Vec::new();

    // 1. Supersession links touching anchor
    if let Some(target_id) = anchor.hit.superseded_by.as_deref()
        && idx_by_id.contains_key(target_id)
        && target_id != anchor_id
    {
        edges.push(GraphEdge {
            source: anchor_id.to_string(),
            target: target_id.to_string(),
            kind: "supersedes".into(),
            weight: 1.0,
            label: "superseded by".into(),
        });
    }
    for r in records {
        if r.hit.superseded_by.as_deref() == Some(anchor_id) && r.hit.id != anchor_id {
            edges.push(GraphEdge {
                source: r.hit.id.clone(),
                target: anchor_id.to_string(),
                kind: "supersedes".into(),
                weight: 1.0,
                label: "superseded by".into(),
            });
        }
    }

    // 2 & 4. Shared files and shared tags vs anchor
    let anchor_files: HashSet<String> = anchor
        .hit
        .files
        .iter()
        .map(|f| {
            f.trim()
                .to_ascii_lowercase()
                .trim_start_matches("./")
                .to_string()
        })
        .filter(|f| !f.is_empty())
        .collect();
    let anchor_tags: HashSet<String> = anchor
        .hit
        .tags
        .iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();

    for (i, other) in records.iter().enumerate() {
        if i == anchor_idx {
            continue;
        }
        if !anchor_files.is_empty() {
            let shared_f: Vec<String> = other
                .hit
                .files
                .iter()
                .map(|f| {
                    f.trim()
                        .to_ascii_lowercase()
                        .trim_start_matches("./")
                        .to_string()
                })
                .filter(|f| anchor_files.contains(f))
                .collect::<HashSet<_>>()
                .into_iter()
                .map(|p| p.rsplit(['/', '\\']).next().unwrap_or(&p).to_string())
                .collect();
            if !shared_f.is_empty() {
                let count = shared_f.len();
                let label = if count == 1 {
                    shared_f[0].clone()
                } else {
                    format!("{count} shared files")
                };
                edges.push(GraphEdge {
                    source: anchor_id.to_string(),
                    target: other.hit.id.clone(),
                    kind: "same_file".into(),
                    weight: 0.85 + 0.04 * (count.min(3) as f64),
                    label,
                });
            }
        }
        if !anchor_tags.is_empty() {
            let shared_t: Vec<String> = other
                .hit
                .tags
                .iter()
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| anchor_tags.contains(t))
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            if !shared_t.is_empty() {
                let label = shared_t
                    .iter()
                    .take(2)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                edges.push(GraphEdge {
                    source: anchor_id.to_string(),
                    target: other.hit.id.clone(),
                    kind: "shared_tag".into(),
                    weight: 0.5 + 0.05 * (shared_t.len().min(4) as f64),
                    label,
                });
            }
        }
    }

    // 3. Same session adjacent neighbors
    if let Some(sid) = anchor.hit.session_id.as_deref().filter(|s| !s.is_empty()) {
        let mut session_idxs: Vec<usize> = records
            .iter()
            .enumerate()
            .filter(|(_, r)| r.hit.session_id.as_deref() == Some(sid))
            .map(|(i, _)| i)
            .collect();
        session_idxs.sort_by(|&a, &b| {
            records[a]
                .created_at
                .cmp(&records[b].created_at)
                .then_with(|| records[a].hit.id.cmp(&records[b].hit.id))
        });
        if let Some(pos) = session_idxs.iter().position(|&idx| idx == anchor_idx) {
            if pos > 0 {
                let prev = session_idxs[pos - 1];
                edges.push(GraphEdge {
                    source: anchor_id.to_string(),
                    target: records[prev].hit.id.clone(),
                    kind: "same_session".into(),
                    weight: 0.75,
                    label: "same session".into(),
                });
            }
            if pos + 1 < session_idxs.len() {
                let next = session_idxs[pos + 1];
                edges.push(GraphEdge {
                    source: anchor_id.to_string(),
                    target: records[next].hit.id.clone(),
                    kind: "same_session".into(),
                    weight: 0.75,
                    label: "same session".into(),
                });
            }
        }
    }

    // 5. Semantic cosine similarity vs anchor (up to 6 nearest matches)
    let vecs = load_node_vectors_locked(conn, records);
    if let Some(ref va) = vecs[anchor_idx] {
        let mut cands = Vec::new();
        for (j, vb_opt) in vecs.iter().enumerate() {
            if j == anchor_idx {
                continue;
            }
            let Some(vb) = vb_opt else {
                continue;
            };
            let same_context = anchor.hit.project_id == records[j].hit.project_id
                || anchor.hit.scope == "global"
                || records[j].hit.scope == "global";
            let min_sim = if same_context { 0.72 } else { 0.80 };
            let sim = cosine_similarity(va, vb);
            if sim >= min_sim {
                cands.push((j, sim));
            }
        }
        cands.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        for (j, sim) in cands.into_iter().take(6) {
            let pct = (sim * 100.0).round() as i32;
            edges.push(GraphEdge {
                source: anchor_id.to_string(),
                target: records[j].hit.id.clone(),
                kind: "semantic_similar".into(),
                weight: sim,
                label: format!("{pct}% semantic"),
            });
        }
    }

    edges
}

fn load_node_vectors_locked(
    conn: &Connection,
    records: &[GraphNodeRecord],
) -> Vec<Option<Vec<f32>>> {
    let mut vecs: Vec<Option<Vec<f32>>> = vec![None; records.len()];
    if records.is_empty() {
        return vecs;
    }
    let idx_by_rowid: HashMap<i64, usize> = records
        .iter()
        .enumerate()
        .map(|(i, r)| (r.rowid, i))
        .collect();
    for chunk in records.chunks(100) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT memory_rowid, embedding FROM memories_vec WHERE memory_rowid IN ({placeholders})"
        );
        if let Ok(mut stmt) = conn.prepare(&sql)
            && let Ok(rows) = stmt.query_map(
                rusqlite::params_from_iter(chunk.iter().map(|r| r.rowid)),
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )
        {
            for (rowid, bytes) in rows.filter_map(Result::ok) {
                if bytes.len() == EMBEDDING_DIM * 4
                    && let Some(&idx) = idx_by_rowid.get(&rowid)
                {
                    let floats: Vec<f32> = bytes
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|c| f32::from_le_bytes(*c))
                        .collect();
                    vecs[idx] = Some(floats);
                }
            }
        }
    }
    vecs
}

fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for (x, y) in a.iter().zip(b.iter()) {
        let xf = *x as f64;
        let yf = *y as f64;
        dot += xf * yf;
        na += xf * xf;
        nb += yf * yf;
    }
    if na <= 0.0 || nb <= 0.0 {
        0.0
    } else {
        dot / (na.sqrt() * nb.sqrt())
    }
}

pub fn display_client_name(id: &str) -> &str {
    match id {
        "claude-code" => "Claude Code",
        "codex" => "Codex",
        "antigravity" => "Antigravity",
        "opencode" => "OpenCode",
        "mcp" => "MCP",
        "ui" => "Manual UI",
        other => other,
    }
}

pub fn display_host_name(host: &str) -> &str {
    match host {
        "t3-code" => "T3 Code",
        "orca" => "Orca",
        "terminal" => "terminal",
        other => other,
    }
}

/// Broadcasts a `raw_event` SSE message with a short server-built preview, never the raw payload.
pub fn raw_event_stream_event(ev: &RawEvent) -> StreamEvent {
    let view = RawEventView {
        id: ev.id.clone(),
        session_id: ev.session_id.clone(),
        project_id: ev.project_id.clone(),
        project_name: None,
        source_client: ev.source_client.clone(),
        event_type: ev.event_type.clone(),
        tool_name: ev.tool_name.clone(),
        preview: summarize_raw_payload(&ev.event_type, ev.tool_name.as_deref(), &ev.payload_json),
        distilled: ev.distilled,
        created_at: ev.created_at.clone(),
    };
    StreamEvent {
        kind: "raw_event".into(),
        timestamp: Utc::now().to_rfc3339(),
        payload: serde_json::to_value(view).unwrap_or_default(),
    }
}

pub fn summarize_raw_payload(
    event_type: &str,
    tool_name: Option<&str>,
    payload_json: &str,
) -> String {
    let parsed: serde_json::Value = serde_json::from_str(payload_json).unwrap_or_default();
    let snippet = match event_type {
        "prompt" => parsed
            .get("prompt")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        "turn_stop" => parsed
            .get("assistant")
            .and_then(|v| v.as_str())
            .unwrap_or("Turn finished")
            .to_string(),
        "distill_result" => {
            let count = |key: &str, one: &str, many: &str| {
                let n = parsed.get(key).and_then(|v| v.as_i64()).unwrap_or(0);
                format!("{n} {}", if n == 1 { one } else { many })
            };
            match parsed.get("error").and_then(|v| v.as_str()) {
                Some(err) => format!("Failed: {err}"),
                None => format!(
                    "{} from {}",
                    count("memories_created", "memory", "memories"),
                    count("events", "event", "events")
                ),
            }
        }
        "recall" => {
            let mem_count = parsed
                .get("memory_ids")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            let mem_label = format!(
                "{mem_count} {}",
                if mem_count == 1 { "memory" } else { "memories" }
            );
            let sources = parsed
                .get("handoff_sources")
                .and_then(|v| v.as_array())
                .filter(|a| !a.is_empty());
            if let Some(sources) = sources {
                let first = &sources[0];
                let client = first
                    .get("client")
                    .and_then(|v| v.as_str())
                    .unwrap_or("mcp");
                let via = first
                    .get("host")
                    .and_then(|v| v.as_str())
                    .filter(|h| !h.is_empty())
                    .map(|h| format!(" via {}", display_host_name(h)))
                    .unwrap_or_default();
                let extra = if sources.len() > 1 {
                    format!(" (+{} more)", sources.len() - 1)
                } else {
                    String::new()
                };
                if mem_count > 0 {
                    format!(
                        "picked up from {}{via}{extra} · {mem_label}",
                        display_client_name(client)
                    )
                } else {
                    format!("picked up from {}{via}{extra}", display_client_name(client))
                }
            } else {
                let prefix = match parsed.get("trigger").and_then(|v| v.as_str()) {
                    Some("session_start") => "Briefing",
                    _ => "Prompt recall",
                };
                format!("{prefix} · {mem_label}")
            }
        }
        _ => {
            let input = parsed.get("input");
            let detail = input
                .and_then(|v| {
                    v.get("CommandLine")
                        .or_else(|| v.get("command"))
                        .or_else(|| v.get("Path"))
                        .or_else(|| v.get("file_path"))
                        .or_else(|| v.get("TargetFile"))
                })
                .and_then(|v| v.as_str())
                .or_else(|| parsed.get("output").and_then(|v| v.as_str()))
                .unwrap_or("");
            let tool = tool_name.unwrap_or("tool");
            if detail.is_empty() {
                tool.to_string()
            } else {
                format!("{tool}: {detail}")
            }
        }
    };
    let clean: String = snippet.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut truncated: String = clean.chars().take(120).collect();
    if clean.chars().count() > 120 {
        truncated.push_str("...");
    }
    truncated
}

fn query_timeline_side(
    conn: &Connection,
    project_id: Option<&str>,
    anchor_time: &str,
    older: bool,
    limit: usize,
) -> Result<Vec<MemoryHit>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let sql = if older {
        format!(
            "{MEMORY_HIT_SELECT} WHERE m.status != 'deleted' AND (?1 IS NULL OR m.project_id = ?1) AND m.created_at < ?2 ORDER BY m.created_at DESC LIMIT ?3"
        )
    } else {
        format!(
            "{MEMORY_HIT_SELECT} WHERE m.status != 'deleted' AND (?1 IS NULL OR m.project_id = ?1) AND m.created_at > ?2 ORDER BY m.created_at ASC LIMIT ?3"
        )
    };
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![project_id, anchor_time, limit as i64], |r| {
        row_to_memory_hit(r, 1.0)
    })?;
    Ok(rows.filter_map(Result::ok).collect())
}

fn sanitize_fts_query(raw: &str) -> Option<String> {
    let tokens: Vec<String> = raw
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|t| !t.is_empty())
        .take(12)
        .map(|t| format!("\"{t}\"*"))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" OR "))
    }
}

fn vec_to_le_bytes(vec: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(vec.len() * 4);
    for &f in vec {
        bytes.extend_from_slice(&f.to_le_bytes());
    }
    bytes
}

fn row_to_session(r: &rusqlite::Row<'_>) -> rusqlite::Result<Session> {
    Ok(Session {
        id: r.get(0)?,
        project_id: r.get(1)?,
        source_client: r.get(2)?,
        external_session_id: r.get(3)?,
        branch: r.get(4)?,
        started_at: r.get(5)?,
        ended_at: r.get(6)?,
        last_turn_at: r.get(7)?,
        status: r.get(8)?,
    })
}

fn row_to_raw_event(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawEvent> {
    Ok(RawEvent {
        id: r.get(0)?,
        session_id: r.get(1)?,
        project_id: r.get(2)?,
        source_client: r.get(3)?,
        event_type: r.get(4)?,
        tool_name: r.get(5)?,
        payload_json: r.get(6)?,
        distilled: r.get::<_, i64>(7)? != 0,
        created_at: r.get(8)?,
    })
}

fn row_to_memory(r: &rusqlite::Row<'_>) -> rusqlite::Result<Memory> {
    let files_json: String = r.get(10)?;
    let tags_json: String = r.get(11)?;
    let clients_json: String = r.get(18)?;
    Ok(Memory {
        id: r.get(0)?,
        scope: r.get(1)?,
        project_id: r.get(2)?,
        project_name: r.get(3)?,
        session_id: r.get(4)?,
        source_client: r.get(5)?,
        memory_type: r.get(6)?,
        title: r.get(7)?,
        summary: r.get(8)?,
        content: r.get(9)?,
        files: serde_json::from_str(&files_json).unwrap_or_default(),
        tags: serde_json::from_str(&tags_json).unwrap_or_default(),
        status: r.get(12)?,
        superseded_by: r.get(13)?,
        created_at: r.get(14)?,
        updated_at: r.get(15)?,
        recall_count: r.get(16)?,
        last_recalled_at: r.get(17)?,
        last_recalled_clients: serde_json::from_str(&clients_json).unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit_vec(idx: usize) -> Vec<f32> {
        let mut v = vec![0.0f32; EMBEDDING_DIM];
        v[idx % EMBEDDING_DIM] = 1.0;
        v
    }

    #[test]
    fn hybrid_fts_and_vector_rrf_plus_supersede() {
        let db = MemoryDb::open_in_memory().unwrap();
        let proj = ProjectIdentity {
            id: "proj_demo".into(),
            name: "demo".into(),
            remote_url: Some("github.com/u/demo".into()),
            root_path: "/tmp/demo".into(),
            branch: Some("main".into()),
        };
        db.upsert_project(&proj).unwrap();

        let m1 = db
            .create_memory(
                NewMemoryInput {
                    scope: Some("project".into()),
                    project_id: Some("proj_demo".into()),
                    session_id: None,
                    source_client: Some("claude-code".into()),
                    memory_type: "decision".into(),
                    title: "Store auth tokens in localStorage".into(),
                    summary: "Initial JWT auth decision".into(),
                    content: "Stored JWT in localStorage temporarily".into(),
                    files: Some(vec!["src/auth.ts".into()]),
                    tags: Some(vec!["auth".into()]),
                    status: None,
                    supersedes_id: None,
                },
                Some(&unit_vec(1)),
            )
            .unwrap();

        let m2 = db
            .create_memory(
                NewMemoryInput {
                    scope: Some("project".into()),
                    project_id: Some("proj_demo".into()),
                    session_id: None,
                    source_client: Some("codex".into()),
                    memory_type: "decision".into(),
                    title: "Migrated session auth to httpOnly cookies".into(),
                    summary: "Replaced localStorage JWT with secure httpOnly cookies".into(),
                    content: "Switched login persistence to httpOnly cookies to prevent XSS".into(),
                    files: Some(vec!["src/auth.ts".into()]),
                    tags: Some(vec!["auth".into(), "security".into()]),
                    status: Some("pinned".into()),
                    supersedes_id: Some(m1.id.clone()),
                },
                Some(&unit_vec(2)),
            )
            .unwrap();

        // Superseded memory excluded by default; vector match finds m2 even with different wording
        let hits = db
            .search_memories(
                &SearchFilter {
                    query: Some("login persistence".into()),
                    project_id: Some("proj_demo".into()),
                    ..Default::default()
                },
                Some(&unit_vec(2)),
            )
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, m2.id);
        assert_eq!(hits[0].source_client, "codex");

        // Briefing respects compact budget and shows cross-client pinned entry
        let (briefing, count) = db.build_session_briefing(Some("proj_demo"), 400).unwrap();
        assert_eq!(count, 1);
        assert!(briefing.contains("httpOnly cookies"));
        assert!(briefing.contains(&m2.id));

        // Regression test: memory_timeline must not deadlock on self.conn Mutex
        let timeline = db.memory_timeline(&m2.id, 3, 3).unwrap();
        assert!(timeline.iter().any(|h| h.id == m2.id));
    }

    #[test]
    fn onboarding_seed_auto_skips_upgrading_users_without_overwriting_explicit_false() {
        // Fresh user stays incomplete
        let fresh = MemoryDb::open_in_memory().unwrap();
        assert!(!fresh.seed_onboarding_if_existing(false).unwrap());
        assert!(!fresh.get_settings().unwrap().onboarding_completed);

        // Upgrading user with detected client config (even on mismatched port) auto-skips
        let upgraded_client = MemoryDb::open_in_memory().unwrap();
        assert!(upgraded_client.seed_onboarding_if_existing(true).unwrap());
        assert!(upgraded_client.get_settings().unwrap().onboarding_completed);

        // Upgrading user with existing memory auto-skips
        let upgraded_mem = MemoryDb::open_in_memory().unwrap();
        upgraded_mem
            .create_memory(
                NewMemoryInput {
                    scope: Some("global".into()),
                    project_id: None,
                    session_id: None,
                    source_client: Some("ui".into()),
                    memory_type: "pattern".into(),
                    title: "Existing".into(),
                    summary: "Prior v0.1.2 memory".into(),
                    content: "Stored before onboarding existed".into(),
                    files: None,
                    tags: None,
                    status: None,
                    supersedes_id: None,
                },
                None,
            )
            .unwrap();
        assert!(upgraded_mem.seed_onboarding_if_existing(false).unwrap());
        assert!(upgraded_mem.get_settings().unwrap().onboarding_completed);

        // Explicit onboarding_completed=false is preserved
        let mut s = upgraded_mem.get_settings().unwrap();
        s.onboarding_completed = false;
        upgraded_mem.save_settings(&s).unwrap();
        assert!(!upgraded_mem.seed_onboarding_if_existing(true).unwrap());
        assert!(!upgraded_mem.get_settings().unwrap().onboarding_completed);
    }

    #[test]
    fn graph_edges_lineage_recalls_and_briefing_breakdown() {
        let db = MemoryDb::open_in_memory().unwrap();
        let proj = ProjectIdentity {
            id: "proj_g".into(),
            name: "graph-proj".into(),
            remote_url: None,
            root_path: "/tmp/graph-proj".into(),
            branch: Some("main".into()),
        };
        db.upsert_project(&proj).unwrap();
        let sess = db
            .upsert_session("proj_g", "codex", "ext-sess-1", Some("main"))
            .unwrap();

        let m1 = db
            .create_memory(
                NewMemoryInput {
                    scope: Some("project".into()),
                    project_id: Some("proj_g".into()),
                    session_id: Some(sess.id.clone()),
                    source_client: Some("codex".into()),
                    memory_type: "decision".into(),
                    title: "Initial auth".into(),
                    summary: "Use cookies".into(),
                    content: "Longer detail body for archive token estimation check".into(),
                    files: Some(vec!["src/auth.rs".into()]),
                    tags: Some(vec!["auth".into(), "security".into()]),
                    status: None,
                    supersedes_id: None,
                },
                Some(&unit_vec(10)),
            )
            .unwrap();

        let m2 = db
            .create_memory(
                NewMemoryInput {
                    scope: Some("project".into()),
                    project_id: Some("proj_g".into()),
                    session_id: Some(sess.id.clone()),
                    source_client: Some("claude-code".into()),
                    memory_type: "decision".into(),
                    title: "Rotated refresh tokens".into(),
                    summary: "Added rotation to auth cookies".into(),
                    content: "Updated src/auth.rs to rotate refresh tokens on every refresh exchange, revoking reused tokens immediately to mitigate replay attacks and token theft across sessions.".repeat(3),
                    files: Some(vec!["src/auth.rs".into()]),
                    tags: Some(vec!["auth".into()]),
                    status: Some("pinned".into()),
                    supersedes_id: Some(m1.id.clone()),
                },
                Some(&unit_vec(10)),
            )
            .unwrap();

        // Record recalls and check sort filters
        db.record_memory_recalls(std::slice::from_ref(&m2.id), "antigravity")
            .unwrap();
        let most_recalled = db
            .search_memories(
                &SearchFilter {
                    project_id: Some("proj_g".into()),
                    sort: Some("most_recalled".into()),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        assert_eq!(most_recalled[0].id, m2.id);
        assert_eq!(most_recalled[0].recall_count, 1);
        assert_eq!(most_recalled[0].last_recalled_clients, vec!["antigravity"]);

        // Graph includes supersedes, same_file, same_session, semantic_similar, shared_tag
        let graph = db
            .build_memory_graph(
                &SearchFilter {
                    project_id: Some("proj_g".into()),
                    include_inactive: Some(true),
                    ..Default::default()
                },
                50,
                None,
            )
            .unwrap();
        assert_eq!(graph.nodes.len(), 2);
        let kinds: HashSet<&str> = graph.edges.iter().map(|e| e.kind.as_str()).collect();
        assert!(kinds.contains("supersedes"));
        assert!(kinds.contains("same_file"));
        assert!(kinds.contains("same_session"));
        assert!(kinds.contains("semantic_similar"));
        assert!(kinds.contains("shared_tag"));

        // Context returns lineage + neighbors + timeline without Mutex deadlock
        let ctx = db.memory_context(&m2.id).unwrap().unwrap();
        assert_eq!(ctx.lineage.len(), 2);
        assert_eq!(ctx.lineage[0].id, m1.id);
        assert_eq!(ctx.lineage[1].id, m2.id);
        assert!(!ctx.neighbors.is_empty());

        // Detailed briefing breakdown
        let (preview, included) = db
            .build_session_briefing_detailed(Some("proj_g"), 450)
            .unwrap();
        assert_eq!(included, vec![m2.id.clone()]);
        assert!(!preview.sections.is_empty());
        assert!(preview.archive_approx_tokens > preview.approx_tokens);
    }

    #[test]
    fn upsert_project_reuses_existing_id_when_remote_url_changes() {
        let db = MemoryDb::open_in_memory().unwrap();
        let p1 = db
            .upsert_project(&ProjectIdentity {
                id: "proj_old_remote".into(),
                name: "nahiarhdlog".into(),
                remote_url: Some("github.com/nahiarhd/nahiarhdlog".into()),
                root_path: "/tmp/0x1log".into(),
                branch: Some("main".into()),
            })
            .unwrap();
        let p2 = db
            .upsert_project(&ProjectIdentity {
                id: "proj_new_remote".into(),
                name: "0x1-log".into(),
                remote_url: Some("github.com/raihan0x1/0x1-log".into()),
                root_path: "/tmp/0x1log".into(),
                branch: Some("main".into()),
            })
            .unwrap();

        assert_eq!(p2.id, p1.id);
        assert_eq!(p2.name, "0x1-log");
        assert_eq!(
            p2.remote_url.as_deref(),
            Some("github.com/raihan0x1/0x1-log")
        );
        assert_eq!(db.list_projects().unwrap().len(), 1);
    }

    #[test]
    fn normalize_legacy_clients_cleans_memory_recall_stats() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("legacy_recall.db");
        let mem_id = {
            let db = MemoryDb::open(&db_path).unwrap();
            let m = db
                .create_memory(
                    NewMemoryInput {
                        scope: Some("global".into()),
                        project_id: None,
                        session_id: None,
                        source_client: Some("antigravity".into()),
                        memory_type: "preference".into(),
                        title: "Legacy recall test".into(),
                        summary: "Checks recall client cleanup".into(),
                        content: "Detail".into(),
                        files: None,
                        tags: None,
                        status: None,
                        supersedes_id: None,
                    },
                    None,
                )
                .unwrap();
            let raw = Connection::open(&db_path).unwrap();
            raw.execute(
                "INSERT INTO memory_recall_stats(memory_id, recall_count, last_recalled_at, clients_json)
                 VALUES (?1, 3, '2026-11-28T00:00:00Z', '[\"go-http-client/1.1\", \"antigravity\", \"Go-http-client/1.1\"]')",
                params![m.id],
            )
            .unwrap();
            raw.execute(
                "DELETE FROM settings WHERE key = '_meta:clients_normalized_v2'",
                [],
            )
            .unwrap();
            m.id
        };

        let reopened = MemoryDb::open(&db_path).unwrap();
        let loaded = reopened.get_memories_by_ids(&[mem_id]).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].recall_count, 3);
        assert_eq!(loaded[0].last_recalled_clients, vec!["mcp", "antigravity"]);
    }

    #[test]
    fn update_memory_invalidates_stale_vector_and_marks_unembedded() {
        let db = MemoryDb::open_in_memory().unwrap();
        let mut vec = vec![0.0f32; crate::db::EMBEDDING_DIM];
        vec[0] = 1.0;
        let created = db
            .create_memory(
                NewMemoryInput {
                    scope: Some("global".into()),
                    project_id: None,
                    session_id: None,
                    source_client: Some("opencode".into()),
                    memory_type: "decision".into(),
                    title: "Original heading".into(),
                    summary: "Original summary".into(),
                    content: "Original body".into(),
                    files: None,
                    tags: None,
                    status: None,
                    supersedes_id: None,
                },
                Some(&vec),
            )
            .unwrap();
        assert!(
            db.memories_missing_embeddings(10, false)
                .unwrap()
                .is_empty()
        );

        db.update_memory(
            &created.id,
            UpdateMemoryInput {
                status: None,
                title: Some("Rewritten heading".into()),
                summary: None,
                content: None,
                files: None,
                tags: None,
                superseded_by: None,
            },
        )
        .unwrap();

        let missing = db.memories_missing_embeddings(10, false).unwrap();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].0, created.id);
    }

    #[test]
    fn delete_memory_creates_tombstone_and_hides_from_all_queries() {
        let db = MemoryDb::open_in_memory().unwrap();
        let proj = ProjectIdentity {
            id: "proj_tomb".into(),
            name: "tomb".into(),
            remote_url: Some("github.com/u/tomb".into()),
            root_path: "/tmp/tomb".into(),
            branch: Some("main".into()),
        };
        db.upsert_project(&proj).unwrap();

        let vec = unit_vec(2);
        let mem = db
            .create_memory(
                NewMemoryInput {
                    scope: Some("project".into()),
                    project_id: Some("proj_tomb".into()),
                    session_id: None,
                    source_client: Some("claude-code".into()),
                    memory_type: "decision".into(),
                    title: "Tombstone vanish sentinel".into(),
                    summary: "Sentinel summary".into(),
                    content: "Sentinel detailed content".into(),
                    files: Some(vec!["src/lib.rs".into()]),
                    tags: Some(vec!["tombstone".into()]),
                    status: Some("pinned".into()),
                    supersedes_id: None,
                },
                Some(&vec),
            )
            .unwrap();
        db.record_memory_recalls(std::slice::from_ref(&mem.id), "claude-code")
            .unwrap();

        assert!(db.delete_memory(&mem.id).unwrap());
        // Deleting a second time returns false (already a tombstone).
        assert!(!db.delete_memory(&mem.id).unwrap());

        assert!(
            db.get_memories_by_ids(std::slice::from_ref(&mem.id))
                .unwrap()
                .is_empty()
        );
        assert!(
            db.search_memories(
                &SearchFilter {
                    query: Some("Sentinel".into()),
                    include_inactive: Some(true),
                    ..Default::default()
                },
                Some(&vec)
            )
            .unwrap()
            .is_empty()
        );
        assert!(
            db.search_memories(
                &SearchFilter {
                    include_inactive: Some(true),
                    ..Default::default()
                },
                None
            )
            .unwrap()
            .is_empty()
        );
        assert!(
            db.build_memory_graph(
                &SearchFilter {
                    include_inactive: Some(true),
                    ..Default::default()
                },
                50,
                None
            )
            .unwrap()
            .nodes
            .is_empty()
        );
        assert!(db.memory_context(&mem.id).unwrap().is_none());
        assert!(db.memory_timeline(&mem.id, 5, 5).unwrap().is_empty());

        let summary = db
            .usage_summary(&Settings::for_testing(), "fts_only".into())
            .unwrap();
        assert_eq!(summary.total_memories, 0);
        let (briefing, count) = db.build_session_briefing(Some("proj_tomb"), 450).unwrap();
        assert_eq!(count, 0);
        assert!(briefing.is_empty());

        db.with_conn(|conn| {
            let (status, title, summary, content, deleted_at): (
                String,
                String,
                String,
                String,
                Option<String>,
            ) = conn.query_row(
                "SELECT status, title, summary, content, deleted_at FROM memories WHERE id = ?1",
                params![mem.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?;
            assert_eq!(status, "deleted");
            assert!(title.is_empty());
            assert!(summary.is_empty());
            assert!(content.is_empty());
            assert!(deleted_at.is_some());
            Ok(())
        })
        .unwrap();
    }
}
