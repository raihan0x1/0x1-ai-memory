use super::MemoryDb;
use super::sessions::active_cutoff;
use crate::config::{Settings, ensure_parent_dir};
use crate::models::{EmbeddingSigStat, OperationUsageStat, UsageEntry, UsageSummary};
use anyhow::Result;
use chrono::Utc;
use rusqlite::params;
use std::path::Path;
use uuid::Uuid;

impl MemoryDb {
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
        let local_only_projects: i64 = conn.query_row(
            "SELECT COUNT(*) FROM projects WHERE privacy_mode = 'local_only'",
            [],
            |r| r.get(0),
        )?;

        let mut emb_stmt = conn.prepare(
            "SELECT COALESCE(em.model_sig, 'unembedded'), m.status, COUNT(*)
             FROM memories m
             LEFT JOIN memory_embeddings_meta em ON em.memory_rowid = m.rowid
             WHERE m.deleted_at IS NULL
             GROUP BY COALESCE(em.model_sig, 'unembedded'), m.status
             ORDER BY COUNT(*) DESC, 1 ASC, 2 ASC",
        )?;
        let embeddings_by_sig: Vec<EmbeddingSigStat> = emb_stmt
            .query_map([], |r| {
                Ok(EmbeddingSigStat {
                    model_sig: r.get(0)?,
                    status: r.get(1)?,
                    count: r.get(2)?,
                })
            })?
            .filter_map(Result::ok)
            .collect();

        let mut op_stmt = conn.prepare(
            "SELECT operation, status, COUNT(*),
                    COALESCE(SUM(input_tokens), 0),
                    COALESCE(SUM(output_tokens), 0),
                    COALESCE(SUM(estimated_cost_usd), 0.0)
             FROM usage_ledger
             WHERE created_at >= ?1 AND created_at < ?2
             GROUP BY operation, status
             ORDER BY operation ASC, status ASC",
        )?;
        let today_usage_by_op: Vec<OperationUsageStat> = op_stmt
            .query_map(params![start, end], |r| {
                Ok(OperationUsageStat {
                    operation: r.get(0)?,
                    status: r.get(1)?,
                    calls: r.get(2)?,
                    input_tokens: r.get(3)?,
                    output_tokens: r.get(4)?,
                    cost_usd: r.get(5)?,
                })
            })?
            .filter_map(Result::ok)
            .collect();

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
            local_only_projects,
            embeddings_by_sig,
            today_usage_by_op,
            daily_token_cap: settings.daily_token_cap,
            daily_cost_cap_usd: settings.daily_cost_cap_usd,
            budget_exhausted,
            active_provider: settings.provider.clone(),
            active_model: settings.model.clone(),
            embedding_status,
        })
    }
}
