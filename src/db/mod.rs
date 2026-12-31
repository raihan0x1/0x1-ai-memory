mod client_usage;
mod graph;
mod memories;
mod portable;
mod replacements;
mod retrospective;
mod search;
mod sessions;
mod usage;

#[cfg(test)]
mod tests;

pub use memories::{DistilledMemoryWrite, HandoffSession};
pub(crate) use memories::{
    MemoryMatchRow, is_stale_skip_status, list_memory_texts_for_matching_locked,
    mark_memory_stale_locked,
};
pub use replacements::{Replacement, ReplacementCheck};
pub(crate) use replacements::{contains_normalized, correction_note};
pub use retrospective::{
    ReviewCorrectionItem, ReviewCounts, ReviewDuplicateItem, ReviewFeedbackItem,
    ReviewMemorySummary, ReviewPromptExample, ReviewPromptPattern, ReviewReport,
};
pub(crate) use search::has_meaningful_fts_tokens;
pub use sessions::{
    BatchFailureOutcome, display_client_name, display_host_name, raw_event_stream_event,
    summarize_raw_payload,
};
pub use usage::UsageRecord;

use crate::config::{EMBEDDING_DIM, Settings, ensure_parent_dir};
use crate::models::*;
use crate::scrub::{redact_secrets, scrub_json_value};
use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, Once};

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
    pub(super) conn: Arc<Mutex<Connection>>,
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
                state TEXT NOT NULL DEFAULT 'pending',
                deferred_reason TEXT,
                deferred_at TEXT,
                created_at TEXT NOT NULL
            );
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

            CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts_trigram USING fts5(
                title,
                tags_json,
                files_json,
                content='memories',
                content_rowid='rowid',
                tokenize='trigram'
            );

            CREATE TRIGGER IF NOT EXISTS memories_trigram_ai AFTER INSERT ON memories BEGIN
                INSERT INTO memories_fts_trigram(rowid, title, tags_json, files_json)
                VALUES (new.rowid, new.title, new.tags_json, new.files_json);
            END;
            CREATE TRIGGER IF NOT EXISTS memories_trigram_ad AFTER DELETE ON memories BEGIN
                INSERT INTO memories_fts_trigram(memories_fts_trigram, rowid, title, tags_json, files_json)
                VALUES ('delete', old.rowid, old.title, old.tags_json, old.files_json);
            END;
            CREATE TRIGGER IF NOT EXISTS memories_trigram_au AFTER UPDATE ON memories BEGIN
                INSERT INTO memories_fts_trigram(memories_fts_trigram, rowid, title, tags_json, files_json)
                VALUES ('delete', old.rowid, old.title, old.tags_json, old.files_json);
                INSERT INTO memories_fts_trigram(rowid, title, tags_json, files_json)
                VALUES (new.rowid, new.title, new.tags_json, new.files_json);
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
                cache_read_tokens INTEGER NOT NULL DEFAULT 0,
                cache_creation_tokens INTEGER NOT NULL DEFAULT 0,
                estimated_cost_usd REAL NOT NULL DEFAULT 0.0,
                cost_known INTEGER NOT NULL DEFAULT 1,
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

            CREATE TABLE IF NOT EXISTS memory_embeddings_meta (
                memory_rowid INTEGER PRIMARY KEY,
                model_sig TEXT NOT NULL,
                embedded_at TEXT NOT NULL
            );

            -- New memories waiting to be compared with older ones. Local to this machine.
            CREATE TABLE IF NOT EXISTS replacement_checks (
                memory_id TEXT PRIMARY KEY,
                attempts INTEGER NOT NULL DEFAULT 0,
                next_attempt_at TEXT,
                created_at TEXT NOT NULL
            );

            -- Dismissed recurring-prompt suggestions in the local Review tab. Local to this machine.
            CREATE TABLE IF NOT EXISTS review_dismissals (
                fingerprint TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                dismissed_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_review_dismissals_project
                ON review_dismissals(project_id);

            CREATE INDEX IF NOT EXISTS idx_mem_emb_meta_sig
                ON memory_embeddings_meta(model_sig);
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
        ensure_column_locked(&conn, "sessions", "host", "host TEXT")?;
        for (col, ddl) in [
            (
                "call1_input_tokens",
                "call1_input_tokens INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "session_input_tokens",
                "session_input_tokens INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "session_output_tokens",
                "session_output_tokens INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "session_cache_read_tokens",
                "session_cache_read_tokens INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "session_cache_creation_tokens",
                "session_cache_creation_tokens INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "session_reported_cost_usd",
                "session_reported_cost_usd REAL",
            ),
            (
                "session_turns_counted",
                "session_turns_counted INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "cache_drop_count",
                "cache_drop_count INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "model_switch_count",
                "model_switch_count INTEGER NOT NULL DEFAULT 0",
            ),
            ("last_model", "last_model TEXT"),
            (
                "transcript_offset",
                "transcript_offset INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "recall_footprint_bytes",
                "recall_footprint_bytes INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "recall_footprint_tokens",
                "recall_footprint_tokens INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "recall_skipped_count",
                "recall_skipped_count INTEGER NOT NULL DEFAULT 0",
            ),
        ] {
            ensure_column_locked(&conn, "sessions", col, ddl)?;
        }
        ensure_column_locked(&conn, "memories", "deleted_at", "deleted_at TEXT")?;
        ensure_column_locked(&conn, "memories", "stale_at", "stale_at TEXT")?;
        ensure_column_locked(&conn, "memories", "stale_reason", "stale_reason TEXT")?;
        ensure_column_locked(
            &conn,
            "memories",
            "corrections_json",
            "corrections_json TEXT NOT NULL DEFAULT '[]'",
        )?;
        ensure_column_locked(&conn, "memories", "corrected_at", "corrected_at TEXT")?;
        ensure_column_locked(
            &conn,
            "usage_ledger",
            "cache_read_tokens",
            "cache_read_tokens INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column_locked(
            &conn,
            "usage_ledger",
            "cache_creation_tokens",
            "cache_creation_tokens INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column_locked(
            &conn,
            "usage_ledger",
            "cost_known",
            "cost_known INTEGER NOT NULL DEFAULT 1",
        )?;
        ensure_column_locked(
            &conn,
            "raw_events",
            "state",
            "state TEXT NOT NULL DEFAULT 'pending'",
        )?;
        ensure_column_locked(
            &conn,
            "raw_events",
            "deferred_reason",
            "deferred_reason TEXT",
        )?;
        ensure_column_locked(&conn, "raw_events", "deferred_at", "deferred_at TEXT")?;
        ensure_column_locked(&conn, "raw_events", "batch_id", "batch_id TEXT")?;
        ensure_column_locked(
            &conn,
            "raw_events",
            "attempts",
            "attempts INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column_locked(
            &conn,
            "raw_events",
            "next_attempt_at",
            "next_attempt_at TEXT",
        )?;
        ensure_column_locked(&conn, "raw_events", "failure_reason", "failure_reason TEXT")?;
        ensure_column_locked(&conn, "raw_events", "failed_at", "failed_at TEXT")?;
        let lifecycle_migrated: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = '_meta:raw_event_lifecycle_v1'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if lifecycle_migrated.is_none() {
            let has_distilled = column_exists_locked(&conn, "raw_events", "distilled")?;
            let tx = conn.unchecked_transaction()?;
            if has_distilled {
                tx.execute(
                    "UPDATE raw_events
                     SET state = CASE WHEN distilled = 1 THEN 'processed' ELSE 'pending' END",
                    [],
                )?;
                tx.execute("DROP INDEX IF EXISTS idx_raw_events_pending", [])?;
                tx.execute("ALTER TABLE raw_events DROP COLUMN distilled", [])?;
            }
            tx.execute(
                "INSERT INTO settings(key, value) VALUES ('_meta:raw_event_lifecycle_v1', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![Utc::now().to_rfc3339()],
            )?;
            tx.commit()?;
        }
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_raw_events_state
             ON raw_events(state, session_id, created_at)",
            [],
        )?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_raw_events_batch
             ON raw_events(batch_id, created_at, id)",
            [],
        )?;
        // Backfill model metadata for pre-existing vectors idempotently.
        let fallback_sig = fallback_embedding_signature_locked(&conn);
        conn.execute(
            "INSERT OR IGNORE INTO memory_embeddings_meta(memory_rowid, model_sig, embedded_at)
             SELECT memory_rowid, ?1, ?2 FROM memories_vec",
            params![fallback_sig, Utc::now().to_rfc3339()],
        )?;
        // One-time rebuild of trigram FTS index for existing databases.
        let trigram_done: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = '_meta:trigram_fts_v1'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if trigram_done.is_none() {
            conn.execute(
                "INSERT INTO memories_fts_trigram(memories_fts_trigram) VALUES('rebuild')",
                [],
            )?;
            conn.execute(
                "INSERT INTO settings(key, value) VALUES ('_meta:trigram_fts_v1', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![Utc::now().to_rfc3339()],
            )?;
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
                tx.execute(
                    "DELETE FROM memory_embeddings_meta WHERE memory_rowid = (SELECT rowid FROM memories WHERE id = ?1)",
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
        get_settings_locked(&conn)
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

    pub fn get_profile(&self) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        get_profile_locked(&conn)
    }

    pub fn set_profile(&self, profile: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        set_profile_locked(&conn, profile)
    }

    /// Runs a closure inside a single SQLite transaction on the locked connection.
    /// The closure MUST NOT call any `&MemoryDb` methods (non-reentrant mutex).
    pub(crate) fn with_transaction<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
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

    /// Runs a closure with exclusive access to the underlying SQLite connection.
    /// The closure MUST NOT call any `&MemoryDb` methods (non-reentrant mutex).
    #[cfg(test)]
    pub(crate) fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = self.conn.lock().unwrap();
        f(&conn)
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

fn get_settings_locked(conn: &Connection) -> Result<Settings> {
    let mut stmt = conn.prepare("SELECT key, value FROM settings")?;
    let mut map = HashMap::new();
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (k, v) = row?;
        map.insert(k, v);
    }
    Ok(Settings::from_map(&map))
}

pub(super) fn get_profile_locked(conn: &Connection) -> Result<Option<String>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = 'profile'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
}

pub(crate) fn set_profile_locked(conn: &Connection, profile: &str) -> Result<()> {
    let trimmed = profile.trim();
    if trimmed.is_empty() {
        conn.execute("DELETE FROM settings WHERE key = 'profile'", [])?;
    } else {
        conn.execute(
            "INSERT INTO settings(key, value) VALUES ('profile', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![trimmed],
        )?;
    }
    Ok(())
}

pub(super) fn read_active_embedding_signature_locked(conn: &Connection) -> Option<String> {
    get_settings_locked(conn)
        .ok()
        .and_then(|s| crate::embed::active_embedding_signature(&s))
}

fn column_exists_locked(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    conn.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name = ?1)"),
        params![column],
        |r| r.get(0),
    )
    .map_err(Into::into)
}

fn ensure_column_locked(
    conn: &Connection,
    table: &str,
    column: &str,
    column_ddl: &str,
) -> Result<()> {
    if !column_exists_locked(conn, table, column)?
        && let Err(err) = conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {column_ddl}"), [])
    {
        // Another process/connection may have added the column concurrently.
        if column_exists_locked(conn, table, column)? {
            return Ok(());
        }
        return Err(err.into());
    }
    Ok(())
}

pub(super) fn fallback_embedding_signature_locked(conn: &Connection) -> String {
    read_active_embedding_signature_locked(conn)
        .unwrap_or_else(|| format!("default:{}", crate::config::EMBEDDING_DIM))
}
