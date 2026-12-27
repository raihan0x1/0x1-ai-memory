use super::MemoryDb;
use crate::models::*;
use crate::project::ProjectIdentity;
use crate::scrub::{redact_secrets, scrub_and_truncate, scrub_json_bounded};
use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct BatchFailureOutcome {
    pub state: String,
    pub attempts: i64,
    pub next_attempt_at: Option<String>,
}

impl MemoryDb {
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

    /// Returns active/non-paused project IDs whose root paths live under `parent_project_id`,
    /// ignoring shallow system roots and the user's home directory.
    pub fn child_project_ids(&self, parent_project_id: &str) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT id, root_paths_json, privacy_mode FROM projects")?;
        let rows: Vec<(String, Vec<String>, String)> = stmt
            .query_map([], |r| {
                let paths_json: String = r.get(1)?;
                Ok((
                    r.get::<_, String>(0)?,
                    serde_json::from_str::<Vec<String>>(&paths_json).unwrap_or_default(),
                    r.get::<_, String>(2)?,
                ))
            })?
            .filter_map(Result::ok)
            .collect();

        let home_norm = dirs::home_dir().map(|p| normalize_dir_path(&p.to_string_lossy()));
        let Some((_, parent_paths, _)) = rows.iter().find(|(id, _, _)| id == parent_project_id)
        else {
            return Ok(Vec::new());
        };

        let parent_prefixes: Vec<String> = parent_paths
            .iter()
            .filter_map(|raw| {
                let norm = normalize_dir_path(raw);
                let path = std::path::Path::new(&norm);
                let normal_count = path
                    .components()
                    .filter(|c| matches!(c, std::path::Component::Normal(_)))
                    .count();
                if crate::project::is_degenerate_workspace_path(path)
                    || normal_count < 2
                    || home_norm.as_deref() == Some(norm.as_str())
                {
                    return None;
                }
                Some(format!("{norm}/"))
            })
            .collect();

        if parent_prefixes.is_empty() {
            return Ok(Vec::new());
        }

        let children = rows
            .into_iter()
            .filter(|(id, paths, privacy_mode)| {
                id != parent_project_id
                    && privacy_mode != "paused"
                    && paths.iter().any(|raw| {
                        let norm = normalize_dir_path(raw);
                        parent_prefixes
                            .iter()
                            .any(|prefix| norm.starts_with(prefix))
                    })
            })
            .map(|(id, _, _)| id)
            .collect();

        Ok(children)
    }

    /// Other projects whose memories a session in `project_id` recalls: its child projects, or,
    /// for a folder with neither git nor children (e.g. a scratch workspace), every other
    /// `full`-privacy project, since such a folder has no project context of its own.
    pub fn recall_project_ids(&self, project_id: &str) -> Result<Vec<String>> {
        let children = self.child_project_ids(project_id)?;
        let Some(project) = self.get_project(project_id)? else {
            return Ok(children);
        };
        let anchored = project
            .root_paths
            .iter()
            .any(|root| std::path::Path::new(root).join(".git").exists());
        if anchored || !children.is_empty() {
            return Ok(children);
        }
        let conn = self.conn.lock().unwrap();
        let mut stmt =
            conn.prepare("SELECT id FROM projects WHERE id != ?1 AND privacy_mode = 'full'")?;
        let ids = stmt
            .query_map([project_id], |r| r.get::<_, String>(0))?
            .filter_map(Result::ok)
            .collect();
        Ok(ids)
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

    pub fn find_session_by_external_id(
        &self,
        source_client: &str,
        external_session_id: &str,
    ) -> Result<Option<Session>> {
        let conn = self.conn.lock().unwrap();
        let client = normalize_client(Some(source_client));
        conn.query_row(
            "SELECT id, project_id, source_client, external_session_id, branch, started_at, ended_at, last_turn_at, status
             FROM sessions WHERE source_client = ?1 AND external_session_id = ?2",
            params![client, external_session_id],
            row_to_session,
        )
        .optional()
        .map_err(Into::into)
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
            let upgraded_project = s.project_id != project_id
                && is_legacy_unknown_project(&conn, &s.project_id)
                && !is_legacy_unknown_project(&conn, project_id);
            if upgraded_project {
                let old_project_id = s.project_id.clone();
                conn.execute(
                    "UPDATE sessions SET project_id = ?2, last_turn_at = ?3, branch = COALESCE(?4, branch), status = 'active' WHERE id = ?1",
                    params![s.id, project_id, now, branch],
                )?;
                conn.execute(
                    "UPDATE raw_events SET project_id = ?2
                     WHERE session_id = ?1 AND project_id = ?3
                       AND state NOT IN ('processed', 'discarded')",
                    params![s.id, project_id, old_project_id],
                )?;
                s.project_id = project_id.to_string();
            } else {
                conn.execute(
                    "UPDATE sessions SET last_turn_at = ?2, branch = COALESCE(?3, branch), status = 'active' WHERE id = ?1",
                    params![s.id, now, branch],
                )?;
            }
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

    pub fn record_session_recall_footprint(
        &self,
        session_id: &str,
        bytes: i64,
        approx_tokens: i64,
    ) -> Result<()> {
        if bytes <= 0 && approx_tokens <= 0 {
            return Ok(());
        }
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE sessions
             SET recall_footprint_bytes = recall_footprint_bytes + ?2,
                 recall_footprint_tokens = recall_footprint_tokens + ?3
             WHERE id = ?1",
            params![session_id, bytes.max(0), approx_tokens.max(0)],
        )?;
        Ok(())
    }

    pub fn increment_session_recall_skipped(&self, session_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE sessions SET recall_skipped_count = recall_skipped_count + 1 WHERE id = ?1",
            params![session_id],
        )?;
        Ok(())
    }

    pub fn list_sessions_paged(
        &self,
        project_id: Option<&str>,
        client: Option<&str>,
        hide_empty: bool,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<SessionSummary>, usize)> {
        let limit = limit.clamp(1, 100) as i64;
        let offset = offset as i64;
        let hide_empty_flag = hide_empty as i64;
        let client = client.map(|c| normalize_client(Some(c)));
        let conn = self.conn.lock().unwrap();
        let total: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sessions s
             WHERE (?1 IS NULL OR s.project_id = ?1)
               AND (?2 IS NULL OR s.source_client = ?2)
               AND (?3 = 0
                    OR EXISTS (SELECT 1 FROM memories m WHERE m.session_id = s.id AND m.status != 'deleted')
                    OR EXISTS (SELECT 1 FROM raw_events r WHERE r.session_id = s.id AND r.state NOT IN ('processed', 'discarded')))",
            params![project_id, client, hide_empty_flag],
            |r| r.get(0),
        )?;
        // Select the page first so the per-session counts run only for its rows.
        let mut stmt = conn.prepare(
            "WITH page AS (
                SELECT * FROM sessions s
                WHERE (?1 IS NULL OR s.project_id = ?1)
                  AND (?2 IS NULL OR s.source_client = ?2)
                  AND (?3 = 0
                       OR EXISTS (SELECT 1 FROM memories m WHERE m.session_id = s.id AND m.status != 'deleted')
                       OR EXISTS (SELECT 1 FROM raw_events r WHERE r.session_id = s.id AND r.state NOT IN ('processed', 'discarded')))
                ORDER BY s.last_turn_at DESC, s.id
                LIMIT ?4 OFFSET ?5
             )
             SELECT s.id, s.project_id, p.name, s.source_client, s.host, s.branch,
                    s.started_at, s.ended_at, s.last_turn_at,
                    CASE WHEN s.ended_at IS NOT NULL OR s.status = 'ended' THEN 'ended'
                         WHEN s.last_turn_at >= ?6 THEN 'active' ELSE 'idle' END,
                    (SELECT COUNT(*) FROM raw_events r WHERE r.session_id = s.id AND r.state = 'pending'),
                    (SELECT COUNT(*) FROM memories m WHERE m.session_id = s.id AND m.status != 'deleted'),
                    s.call1_input_tokens, s.session_input_tokens, s.session_output_tokens,
                    s.session_cache_read_tokens, s.session_cache_creation_tokens,
                    s.session_reported_cost_usd, s.session_turns_counted,
                    s.cache_drop_count, s.model_switch_count, s.last_model,
                    s.recall_footprint_bytes, s.recall_footprint_tokens, s.recall_skipped_count,
                    (SELECT COUNT(*) FROM raw_events r WHERE r.session_id = s.id AND r.state = 'deferred'),
                    (SELECT r.deferred_reason FROM raw_events r
                     WHERE r.session_id = s.id AND r.state = 'deferred'
                     ORDER BY COALESCE(r.deferred_at, r.created_at) DESC, r.id DESC LIMIT 1),
                    (SELECT COUNT(*) FROM raw_events r WHERE r.session_id = s.id AND r.state = 'failed'),
                    (SELECT r.failure_reason FROM raw_events r
                     WHERE r.session_id = s.id AND r.state = 'failed'
                     ORDER BY COALESCE(r.failed_at, r.created_at) DESC, r.id DESC LIMIT 1)
             FROM page s
             LEFT JOIN projects p ON p.id = s.project_id
             ORDER BY s.last_turn_at DESC, s.id",
        )?;
        let rows = stmt.query_map(
            params![
                project_id,
                client,
                hide_empty_flag,
                limit,
                offset,
                active_cutoff()
            ],
            |r| {
                let call1_input_tokens: i64 = r.get(12)?;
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
                    call1_input_tokens,
                    heavy_call1: call1_input_tokens >= HEAVY_CALL1_TOKENS,
                    session_input_tokens: r.get(13)?,
                    session_output_tokens: r.get(14)?,
                    session_cache_read_tokens: r.get(15)?,
                    session_cache_creation_tokens: r.get(16)?,
                    session_reported_cost_usd: r.get(17)?,
                    session_turns_counted: r.get(18)?,
                    cache_drop_count: r.get(19)?,
                    model_switch_count: r.get(20)?,
                    last_model: r.get(21)?,
                    recall_footprint_bytes: r.get(22)?,
                    recall_footprint_tokens: r.get(23)?,
                    recall_skipped_count: r.get(24)?,
                    deferred_events: r.get(25)?,
                    deferred_reason: r.get(26)?,
                    failed_events: r.get(27)?,
                    failed_reason: r.get(28)?,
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

    /// An event the Daemon produced itself (ADR 0003): stored in the terminal state directly, so
    /// it is never Distillation input, and it never touches the session's last activity.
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
        insert_event_locked(
            &conn,
            session_id,
            project_id,
            source_client,
            event_type,
            tool_name,
            payload_json,
            daemon,
        )
    }

    pub fn pending_events_for_session(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<RawEvent>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, project_id, source_client, event_type, tool_name, payload_json,
                    state, deferred_reason, created_at, batch_id, attempts, next_attempt_at, failure_reason
             FROM raw_events WHERE session_id = ?1 AND state = 'pending'
             ORDER BY created_at ASC, id ASC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![session_id, limit as i64], row_to_raw_event)?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    /// Distillation input for a session: Pending events plus Deferred events that must be
    /// re-evaluated when their blocking condition may have cleared.
    pub fn queue_events_for_session(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<RawEvent>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, project_id, source_client, event_type, tool_name, payload_json,
                    state, deferred_reason, created_at, batch_id, attempts, next_attempt_at, failure_reason
             FROM raw_events
             WHERE session_id = ?1 AND state IN ('pending', 'deferred')
             ORDER BY created_at ASC, id ASC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![session_id, limit as i64], row_to_raw_event)?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    /// The earliest Raw Event still on the lifecycle path for a session. Only this event's
    /// unresolved Distillation Batch may be offered to the model.
    pub fn earliest_unresolved_event(&self, session_id: &str) -> Result<Option<RawEvent>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, project_id, source_client, event_type, tool_name, payload_json,
                    state, deferred_reason, created_at, batch_id, attempts, next_attempt_at, failure_reason
             FROM raw_events
             WHERE session_id = ?1 AND state IN ('pending', 'deferred', 'failed')
             ORDER BY created_at ASC, id ASC LIMIT 1",
        )?;
        let mut rows = stmt.query_map(params![session_id], row_to_raw_event)?;
        Ok(rows.next().transpose()?)
    }

    pub fn batch_events(&self, batch_id: &str) -> Result<Vec<RawEvent>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, session_id, project_id, source_client, event_type, tool_name, payload_json,
                    state, deferred_reason, created_at, batch_id, attempts, next_attempt_at, failure_reason
             FROM raw_events
             WHERE batch_id = ?1 AND state IN ('pending', 'deferred', 'failed')
             ORDER BY created_at ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![batch_id], row_to_raw_event)?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    /// Stamps the first attempts of a new Distillation Batch before the model is called. The
    /// events keep their capture order; later Pending events are not part of this batch.
    pub fn claim_distillation_batch(
        &self,
        session_id: &str,
        event_ids: &[String],
    ) -> Result<Option<String>> {
        if event_ids.is_empty() {
            return Ok(None);
        }
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let unresolved_batches: i64 = tx.query_row(
            "SELECT COUNT(*) FROM raw_events
             WHERE session_id = ?1 AND batch_id IS NOT NULL
               AND state IN ('pending', 'deferred', 'failed')",
            params![session_id],
            |r| r.get(0),
        )?;
        if unresolved_batches > 0 {
            return Ok(None);
        }
        let batch_id = format!("bat_{}", Uuid::now_v7().simple());
        for id in event_ids {
            let changed = tx.execute(
                "UPDATE raw_events SET batch_id = ?2
                 WHERE id = ?1 AND session_id = ?3 AND state = 'pending' AND batch_id IS NULL",
                params![id, batch_id, session_id],
            )?;
            if changed != 1 {
                anyhow::bail!("Raw Event {id} is no longer eligible for a new Distillation Batch");
            }
        }
        tx.commit()?;
        Ok(Some(batch_id))
    }

    pub fn record_batch_failure(
        &self,
        batch_id: &str,
        failure_reason: &str,
        retryable: bool,
        now: DateTime<Utc>,
    ) -> Result<BatchFailureOutcome> {
        let conn = self.conn.lock().unwrap();
        let reason = scrub_and_truncate(failure_reason, 800);
        let tx = conn.unchecked_transaction()?;
        let attempts: i64 = tx
            .query_row(
                "SELECT attempts FROM raw_events
                 WHERE batch_id = ?1 AND state = 'pending'
                 ORDER BY created_at ASC, id ASC LIMIT 1",
                params![batch_id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("No unresolved Distillation Batch {batch_id}"))?;
        let attempts = attempts + 1;
        let failed = !retryable || attempts >= 3;
        let (state, next_attempt_at, failed_at) = if failed {
            (RAW_EVENT_STATE_FAILED, None, Some(now.to_rfc3339()))
        } else {
            let delay = if attempts == 1 { 1 } else { 10 };
            (
                RAW_EVENT_STATE_PENDING,
                Some((now + chrono::Duration::minutes(delay)).to_rfc3339()),
                None,
            )
        };
        tx.execute(
            "UPDATE raw_events
             SET state = ?2, attempts = ?3, next_attempt_at = ?4,
                 failure_reason = ?5, failed_at = ?6, deferred_reason = NULL, deferred_at = NULL
             WHERE batch_id = ?1 AND state = 'pending'",
            params![
                batch_id,
                state,
                attempts,
                next_attempt_at,
                reason,
                failed_at
            ],
        )?;
        tx.commit()?;
        Ok(BatchFailureOutcome {
            state: state.to_string(),
            attempts,
            next_attempt_at,
        })
    }

    /// Resets the blocking Failed batch so the next attempt is due immediately. Returns the
    /// number of Raw Events reset; zero means there was no Failed batch to resolve.
    pub fn retry_blocking_failed_batch(&self, session_id: &str) -> Result<usize> {
        self.resolve_blocking_failed_batch(session_id, RAW_EVENT_STATE_PENDING)
    }

    /// Removes the blocking Failed batch from the queue without creating memories.
    pub fn discard_blocking_failed_batch(&self, session_id: &str) -> Result<usize> {
        self.resolve_blocking_failed_batch(session_id, RAW_EVENT_STATE_DISCARDED)
    }

    fn resolve_blocking_failed_batch(&self, session_id: &str, target_state: &str) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let Some((earliest_state, batch_id, event_id)) =
            earliest_unresolved_identity(&tx, session_id)?
        else {
            return Ok(0);
        };
        if earliest_state != RAW_EVENT_STATE_FAILED {
            return Ok(0);
        }
        let changed = if let Some(batch_id) = batch_id {
            tx.execute(
                "UPDATE raw_events
                 SET state = ?2, attempts = 0, next_attempt_at = NULL,
                     failure_reason = NULL, failed_at = NULL, deferred_reason = NULL, deferred_at = NULL
                 WHERE batch_id = ?1 AND state = 'failed'",
                params![batch_id, target_state],
            )?
        } else {
            tx.execute(
                "UPDATE raw_events
                 SET state = ?2, attempts = 0, next_attempt_at = NULL,
                     failure_reason = NULL, failed_at = NULL, deferred_reason = NULL, deferred_at = NULL
                 WHERE id = ?1 AND state = 'failed'",
                params![event_id, target_state],
            )?
        };
        tx.commit()?;
        Ok(changed)
    }

    pub fn sessions_with_due_retries(&self, now: DateTime<Utc>) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let now = now.to_rfc3339();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT session_id
             FROM raw_events
             WHERE state = 'pending' AND next_attempt_at IS NOT NULL AND next_attempt_at <= ?1
             ORDER BY next_attempt_at ASC",
        )?;
        let rows = stmt.query_map(params![now], |r| r.get::<_, String>(0))?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn sessions_with_idle_pending_events(
        &self,
        idle_seconds: i64,
        now: DateTime<Utc>,
    ) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let cutoff = (now - chrono::Duration::seconds(idle_seconds)).to_rfc3339();
        let now_str = now.to_rfc3339();
        let mut stmt = conn.prepare(
            "SELECT r.session_id
             FROM raw_events r
             WHERE r.state = 'pending'
               AND (r.next_attempt_at IS NULL OR r.next_attempt_at <= ?2)
               AND NOT EXISTS (
                   SELECT 1 FROM raw_events f
                   WHERE f.session_id = r.session_id AND f.state = 'failed'
               )
             GROUP BY r.session_id
             HAVING MAX(r.created_at) <= ?1
             LIMIT 10",
        )?;
        let rows = stmt.query_map(params![cutoff, now_str], |r| r.get::<_, String>(0))?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn sessions_with_deferred_events(&self) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT r.session_id
             FROM raw_events r
             WHERE r.state = 'deferred'
             GROUP BY r.session_id
             ORDER BY MAX(r.created_at) DESC",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn sessions_with_any_pending_events(&self, limit: usize) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let limit = limit.clamp(1, 50) as i64;
        let mut stmt = conn.prepare(
            "SELECT r.session_id
             FROM raw_events r
             WHERE r.state = 'pending'
               AND NOT EXISTS (
                   SELECT 1 FROM raw_events f
                   WHERE f.session_id = r.session_id AND f.state = 'failed'
               )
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
                "AND r.event_type IN ('prompt', 'turn_stop', 'tool_error', 'distill_result', 'recall', 'cache_drop', 'model_switch')"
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
                    r.event_type, r.tool_name, r.payload_json, r.state, r.deferred_reason, r.created_at,
                    r.failure_reason, r.attempts, r.next_attempt_at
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
                        state: r.get(8)?,
                        deferred_reason: r.get(9)?,
                        created_at: r.get(10)?,
                        failure_reason: r.get(11)?,
                        attempts: r.get(12)?,
                        next_attempt_at: r.get(13)?,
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

    pub fn mark_session_waiting_events_deferred(
        &self,
        session_id: &str,
        reason: &str,
        now: DateTime<Utc>,
    ) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let now = now.to_rfc3339();
        let changed = conn.execute(
            "UPDATE raw_events
             SET state = 'deferred', deferred_reason = ?2, deferred_at = ?3,
                 next_attempt_at = NULL, failure_reason = NULL, failed_at = NULL
             WHERE session_id = ?1 AND state IN ('pending', 'deferred')
               AND (state != 'deferred' OR deferred_reason IS NOT ?2)",
            params![session_id, reason, now],
        )?;
        Ok(changed)
    }

    pub fn mark_session_deferred_events_pending(&self, session_id: &str) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE raw_events SET state = 'pending', deferred_reason = NULL, deferred_at = NULL
             WHERE session_id = ?1 AND state = 'deferred'",
            params![session_id],
        )?;
        Ok(changed)
    }

    pub fn prune_old_raw_events(&self, retention_days: i64, now: DateTime<Utc>) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let cutoff_processed = (now - chrono::Duration::days(retention_days.max(1))).to_rfc3339();
        let cutoff_stale = (now - chrono::Duration::days((retention_days * 2).max(2))).to_rfc3339();
        let n1 = conn.execute(
            "DELETE FROM raw_events WHERE state = 'processed' AND created_at < ?1",
            params![cutoff_processed],
        )?;
        let n2 = conn.execute(
            "DELETE FROM raw_events WHERE created_at < ?1",
            params![cutoff_stale],
        )?;
        Ok(n1 + n2)
    }

    /// Builds a deterministic (<300 token, 0 LLM) snapshot of the active session's state
    /// for post-compaction recovery from already-captured `raw_events` and session memories.
    pub fn build_compaction_snapshot(&self, session_id: &str, max_chars: usize) -> Result<String> {
        let conn = self.conn.lock().unwrap();
        let branch: Option<String> = conn
            .query_row(
                "SELECT branch FROM sessions WHERE id = ?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten()
            .filter(|b: &String| !b.trim().is_empty());

        let mut ev_stmt = conn.prepare(
            "SELECT event_type, tool_name, payload_json FROM raw_events
             WHERE session_id = ?1 AND event_type IN ('prompt', 'tool_use', 'tool_error')
             ORDER BY created_at DESC, id DESC LIMIT 40",
        )?;
        let raw_rows: Vec<(String, Option<String>, String)> = ev_stmt
            .query_map(params![session_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .filter_map(Result::ok)
            .collect();

        let mut mem_stmt = conn.prepare(
            "SELECT id, title FROM memories
             WHERE session_id = ?1 AND status IN ('active', 'pinned')
             ORDER BY updated_at DESC LIMIT 3",
        )?;
        let memories: Vec<(String, String)> = mem_stmt
            .query_map(params![session_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .filter_map(Result::ok)
            .collect();

        let items = collect_compaction_items(&raw_rows);
        Ok(render_compaction_snapshot(
            branch.as_deref(),
            &items,
            &memories,
            max_chars,
        ))
    }
}

#[derive(Default)]
struct CompactionItems {
    prompts: Vec<String>,
    files: Vec<String>,
    errors: Vec<String>,
    commands: Vec<String>,
}

fn collect_compaction_items(rows: &[(String, Option<String>, String)]) -> CompactionItems {
    let mut items = CompactionItems::default();
    for (event_type, tool_name, payload_json) in rows {
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(payload_json) {
            record_compaction_event(&mut items, event_type, tool_name.as_deref(), &parsed);
        }
    }
    items.prompts.reverse();
    items.errors.reverse();
    items.commands.reverse();
    items
}

fn record_compaction_event(
    items: &mut CompactionItems,
    event_type: &str,
    tool_name: Option<&str>,
    parsed: &serde_json::Value,
) {
    match event_type {
        "prompt" => push_opt(&mut items.prompts, extract_snapshot_prompt(parsed), 3),
        "tool_error" => {
            push_opt(
                &mut items.errors,
                extract_snapshot_error(tool_name, parsed),
                2,
            );
            push_opt(&mut items.files, extract_snapshot_file(parsed), 8);
        }
        "tool_use" => match extract_snapshot_file(parsed) {
            Some(file) => push_unique_bounded(&mut items.files, file, 8),
            None => push_opt(&mut items.commands, extract_snapshot_command(parsed), 3),
        },
        _ => {}
    }
}

fn push_opt(target: &mut Vec<String>, item: Option<String>, max_items: usize) {
    if let Some(val) = item {
        push_unique_bounded(target, val, max_items);
    }
}

fn extract_snapshot_prompt(parsed: &serde_json::Value) -> Option<String> {
    let raw = parsed.get("prompt")?.as_str()?;
    let cleaned = redact_secrets(raw).replace("[PRIVATE]", "");
    collapse_and_truncate(&cleaned, 140)
}

fn extract_snapshot_file(parsed: &serde_json::Value) -> Option<String> {
    let input = parsed.get("input")?;
    let raw = input
        .get("file_path")
        .or_else(|| input.get("Path"))
        .or_else(|| input.get("TargetFile"))
        .or_else(|| input.get("path"))
        .and_then(|v| v.as_str())?;
    let cleaned = redact_secrets(raw);
    collapse_and_truncate(&cleaned, 120)
}

fn extract_snapshot_command(parsed: &serde_json::Value) -> Option<String> {
    let input = parsed.get("input")?;
    let raw = input
        .get("CommandLine")
        .or_else(|| input.get("command"))
        .or_else(|| input.get("cmd"))
        .and_then(|v| v.as_str())?;
    let cleaned = redact_secrets(raw);
    collapse_and_truncate(&cleaned, 100)
}

fn extract_snapshot_error(tool_name: Option<&str>, parsed: &serde_json::Value) -> Option<String> {
    let tool = tool_name.unwrap_or("tool");
    let raw_out = parsed
        .get("output")
        .and_then(|v| {
            v.as_str()
                .map(ToOwned::to_owned)
                .or_else(|| {
                    v.get("message")
                        .and_then(|m| m.as_str())
                        .map(ToOwned::to_owned)
                })
                .or_else(|| Some(v.to_string()))
        })
        .unwrap_or_default();
    let detail = collapse_and_truncate(&redact_secrets(&raw_out), 140)
        .or_else(|| extract_snapshot_command(parsed))
        .unwrap_or_else(|| "tool failed".into());
    Some(format!("[{tool}] {detail}"))
}

fn push_unique_bounded(target: &mut Vec<String>, item: String, max_items: usize) {
    if target.len() < max_items && !target.iter().any(|existing| existing == &item) {
        target.push(item);
    }
}

fn collapse_and_truncate(raw: &str, max_chars: usize) -> Option<String> {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.chars().count() <= max_chars {
        return Some(collapsed);
    }
    let prefix: String = collapsed
        .chars()
        .take(max_chars.saturating_sub(3))
        .collect();
    Some(format!("{prefix}..."))
}

fn append_bounded_line(buf: &mut String, line: &str, max_chars: usize) -> bool {
    if buf.len() + line.len() > max_chars {
        return false;
    }
    buf.push_str(line);
    true
}

fn render_compaction_snapshot(
    branch: Option<&str>,
    items: &CompactionItems,
    memories: &[(String, String)],
    max_chars: usize,
) -> String {
    let has_activity = !items.prompts.is_empty()
        || !items.files.is_empty()
        || !items.errors.is_empty()
        || !items.commands.is_empty()
        || !memories.is_empty();
    if !has_activity || max_chars < 64 {
        return String::new();
    }
    let mut buf = String::from("## Compaction Resume (Current Session State)\n");
    if let Some(b) = branch {
        append_bounded_line(&mut buf, &format!("- Branch: `{b}`\n"), max_chars);
    }
    if !items.files.is_empty() {
        let joined = items
            .files
            .iter()
            .map(|f| format!("`{f}`"))
            .collect::<Vec<_>>()
            .join(", ");
        append_bounded_line(&mut buf, &format!("- Files touched: {joined}\n"), max_chars);
    }
    for err in &items.errors {
        append_bounded_line(&mut buf, &format!("- Recent error: {err}\n"), max_chars);
    }
    for prompt in &items.prompts {
        append_bounded_line(&mut buf, &format!("- Prompt: \"{prompt}\"\n"), max_chars);
    }
    if !items.commands.is_empty() {
        let joined = items
            .commands
            .iter()
            .map(|c| format!("`{c}`"))
            .collect::<Vec<_>>()
            .join("; ");
        append_bounded_line(
            &mut buf,
            &format!("- Recent commands: {joined}\n"),
            max_chars,
        );
    }
    for (id, title) in memories {
        append_bounded_line(
            &mut buf,
            &format!("- Session memory: {title} (id:{id})\n"),
            max_chars,
        );
    }
    buf.trim_end().to_string()
}

/// An unended session is an Active Session when its last activity is within this window.
pub(super) const ACTIVE_SESSION_MINUTES: i64 = 30;

pub(super) fn active_cutoff() -> String {
    (Utc::now() - chrono::Duration::minutes(ACTIVE_SESSION_MINUTES)).to_rfc3339()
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
        state: ev.state.clone(),
        deferred_reason: ev.deferred_reason.clone(),
        failure_reason: ev.failure_reason.clone(),
        attempts: ev.attempts,
        next_attempt_at: ev.next_attempt_at.clone(),
        created_at: ev.created_at.clone(),
    };
    StreamEvent {
        kind: "raw_event".into(),
        timestamp: Utc::now().to_rfc3339(),
        payload: serde_json::to_value(view).unwrap_or_default(),
    }
}

fn summarize_distill_result(parsed: &serde_json::Value) -> String {
    let count = |key: &str, one: &str, many: &str| {
        let n = parsed.get(key).and_then(|v| v.as_i64()).unwrap_or(0);
        format!("{n} {}", if n == 1 { one } else { many })
    };
    if let Some(err) = parsed.get("error").and_then(|v| v.as_str()) {
        let outcome = parsed.get("outcome").and_then(|v| v.as_str());
        let attempts = parsed.get("attempts").and_then(|v| v.as_i64());
        return match (outcome, attempts) {
            (Some(RAW_EVENT_STATE_PENDING), Some(n)) => {
                format!("Failed: {err} (attempt {n}/3, retry scheduled)")
            }
            _ => format!("Failed: {err}"),
        };
    }
    let mut summary = format!(
        "{} from {}",
        count("memories_created", "memory", "memories"),
        count("events", "event", "events")
    );
    let skipped = parsed
        .get("skipped_count")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    if skipped > 0 {
        let first_reason = parsed
            .get("skipped")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .and_then(|item| item.get("reason"))
            .and_then(|v| v.as_str());
        match first_reason {
            Some(reason) => summary.push_str(&format!(" · {skipped} skipped ({reason})")),
            None => summary.push_str(&format!(" · {skipped} skipped")),
        }
    }
    let unchecked = parsed
        .get("unchecked")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    if unchecked > 0 {
        summary.push_str(&format!(
            " · {unchecked} saved without review (check failed)"
        ));
    }
    summary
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
        "distill_result" => summarize_distill_result(&parsed),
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
                    Some("compact_resume") => "Compaction resume",
                    _ => "Prompt recall",
                };
                format!("{prefix} · {mem_label}")
            }
        }
        "cache_drop" => {
            let pct = parsed
                .get("cache_hit_pct")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let uncached = parsed
                .get("uncached_tokens")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let model = parsed
                .get("model")
                .and_then(|v| v.as_str())
                .map(|m| format!(" · {m}"))
                .unwrap_or_default();
            format!("Cache drop to {pct:.1}% hit ({uncached} uncached tok){model}")
        }
        "model_switch" => {
            let from = parsed
                .get("from_model")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let to = parsed
                .get("to_model")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            format!("Model switched: {from} -> {to}")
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

fn normalize_dir_path(raw: &str) -> String {
    let norm = raw.trim().replace('\\', "/");
    if norm.len() > 1 {
        norm.trim_end_matches('/').to_string()
    } else {
        norm
    }
}

pub(super) fn is_legacy_unknown_project(conn: &Connection, project_id: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM projects WHERE id = ?1 AND name = 'unknown-project' AND root_paths_json = '[\"/\"]'",
        params![project_id],
        |_| Ok(true),
    )
    .optional()
    .ok()
    .flatten()
    .unwrap_or(false)
}

pub(super) fn row_to_session(r: &rusqlite::Row<'_>) -> rusqlite::Result<Session> {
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

fn earliest_unresolved_identity(
    conn: &Connection,
    session_id: &str,
) -> Result<Option<(String, Option<String>, String)>> {
    Ok(conn
        .query_row(
            "SELECT state, batch_id, id FROM raw_events
             WHERE session_id = ?1 AND state IN ('pending', 'deferred', 'failed')
             ORDER BY created_at ASC, id ASC LIMIT 1",
            params![session_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?)
}

pub(super) fn insert_daemon_event_locked(
    conn: &Connection,
    session_id: &str,
    project_id: &str,
    source_client: &str,
    event_type: &str,
    payload_json: &str,
) -> Result<RawEvent> {
    insert_event_locked(
        conn,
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
fn insert_event_locked(
    conn: &Connection,
    session_id: &str,
    project_id: &str,
    source_client: &str,
    event_type: &str,
    tool_name: Option<&str>,
    payload_json: &str,
    daemon: bool,
) -> Result<RawEvent> {
    let id = format!("evt_{}", Uuid::now_v7().simple());
    let now = Utc::now().to_rfc3339();
    let client = normalize_client(Some(source_client));
    let state = if daemon {
        RAW_EVENT_STATE_PROCESSED
    } else {
        RAW_EVENT_STATE_PENDING
    };
    // Truncate per field so a stored payload stays valid JSON and previews keep working.
    let clean_payload = match serde_json::from_str::<serde_json::Value>(payload_json) {
        Ok(v) => scrub_json_bounded(&v, 6_000),
        Err(_) => scrub_and_truncate(payload_json, 6_000),
    };
    conn.execute(
        "INSERT INTO raw_events(id, session_id, project_id, source_client, event_type, tool_name, payload_json, state, deferred_reason, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9)",
        params![id, session_id, project_id, client, event_type, tool_name, clean_payload, state, now],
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
        state: state.to_string(),
        deferred_reason: None,
        created_at: now,
        batch_id: None,
        attempts: 0,
        next_attempt_at: None,
        failure_reason: None,
    })
}

pub(super) fn row_to_raw_event(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawEvent> {
    Ok(RawEvent {
        id: r.get(0)?,
        session_id: r.get(1)?,
        project_id: r.get(2)?,
        source_client: r.get(3)?,
        event_type: r.get(4)?,
        tool_name: r.get(5)?,
        payload_json: r.get(6)?,
        state: r.get(7)?,
        deferred_reason: r.get(8)?,
        created_at: r.get(9)?,
        batch_id: r.get(10)?,
        attempts: r.get(11)?,
        next_attempt_at: r.get(12)?,
        failure_reason: r.get(13)?,
    })
}
