use super::MemoryDb;
use super::sessions::insert_daemon_event_locked;
use crate::client_usage::{CACHE_DROP_HIT_PCT_THRESHOLD, CACHE_DROP_UNCACHED_MIN, TurnUsageDelta};
use crate::models::{RawEvent, normalize_client};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;

struct UsageTarget<'a> {
    session_id: &'a str,
    project_id: &'a str,
    client: &'a str,
}

struct SessionUsageRow {
    call1_input: i64,
    in_tok: i64,
    out_tok: i64,
    cache_read: i64,
    cache_creation: i64,
    reported_cost: Option<f64>,
    turns_counted: i64,
    cache_drops: i64,
    model_switches: i64,
    last_model: Option<String>,
    transcript_offset: i64,
}

impl MemoryDb {
    pub fn get_session_transcript_offset(&self, session_id: &str) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        let offset = conn
            .query_row(
                "SELECT transcript_offset FROM sessions WHERE id = ?1",
                params![session_id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .unwrap_or(0);
        Ok(offset.max(0))
    }

    /// Applies parsed Client Session Usage deltas atomically inside one SQLite transaction.
    /// Emits lightweight `distilled = 1` anomaly rows (`cache_drop`, `model_switch`) without
    /// modifying `sessions.last_turn_at` or `sessions.status` (ADR-0003 & ADR-0005).
    pub fn apply_client_usage_deltas(
        &self,
        session_id: &str,
        project_id: &str,
        source_client: &str,
        deltas: &[TurnUsageDelta],
        new_offset: Option<i64>,
    ) -> Result<Vec<RawEvent>> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;

        let Some(mut st) = load_session_usage_locked(&tx, session_id)? else {
            return Ok(Vec::new());
        };
        let client = normalize_client(Some(source_client));
        let target = UsageTarget {
            session_id,
            project_id,
            client: &client,
        };
        let mut anomalies = Vec::new();

        for delta in deltas {
            if delta.has_usage() {
                apply_single_delta_locked(&tx, &mut st, &target, delta, &mut anomalies)?;
            }
        }
        if let Some(off) = new_offset {
            st.transcript_offset = off.max(0);
        }
        save_session_usage_locked(&tx, session_id, &st)?;
        tx.commit()?;
        Ok(anomalies)
    }
}

fn load_session_usage_locked(
    conn: &Connection,
    session_id: &str,
) -> Result<Option<SessionUsageRow>> {
    conn.query_row(
        "SELECT call1_input_tokens, session_input_tokens, session_output_tokens,
                session_cache_read_tokens, session_cache_creation_tokens,
                session_reported_cost_usd, session_turns_counted,
                cache_drop_count, model_switch_count, last_model, transcript_offset
         FROM sessions WHERE id = ?1",
        params![session_id],
        |r| {
            Ok(SessionUsageRow {
                call1_input: r.get(0)?,
                in_tok: r.get(1)?,
                out_tok: r.get(2)?,
                cache_read: r.get(3)?,
                cache_creation: r.get(4)?,
                reported_cost: r.get(5)?,
                turns_counted: r.get(6)?,
                cache_drops: r.get(7)?,
                model_switches: r.get(8)?,
                last_model: r.get(9)?,
                transcript_offset: r.get(10)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

fn save_session_usage_locked(
    conn: &Connection,
    session_id: &str,
    st: &SessionUsageRow,
) -> Result<()> {
    conn.execute(
        "UPDATE sessions
         SET call1_input_tokens = ?2,
             session_input_tokens = ?3,
             session_output_tokens = ?4,
             session_cache_read_tokens = ?5,
             session_cache_creation_tokens = ?6,
             session_reported_cost_usd = ?7,
             session_turns_counted = ?8,
             cache_drop_count = ?9,
             model_switch_count = ?10,
             last_model = ?11,
             transcript_offset = ?12
         WHERE id = ?1",
        params![
            session_id,
            st.call1_input,
            st.in_tok,
            st.out_tok,
            st.cache_read,
            st.cache_creation,
            st.reported_cost,
            st.turns_counted,
            st.cache_drops,
            st.model_switches,
            st.last_model,
            st.transcript_offset,
        ],
    )?;
    Ok(())
}

fn apply_single_delta_locked(
    conn: &Connection,
    st: &mut SessionUsageRow,
    target: &UsageTarget<'_>,
    delta: &TurnUsageDelta,
    anomalies: &mut Vec<RawEvent>,
) -> Result<()> {
    // Deduplicate cross-hook Codex snapshots whose cumulative totals match already-stored totals.
    if let Some((cum_in, cum_out)) = delta.cumulative_totals
        && st.turns_counted > 0
        && cum_in == st.in_tok
        && cum_out == st.out_tok
    {
        return Ok(());
    }

    let turn_num = st.turns_counted + 1;
    if st.turns_counted == 0 {
        st.call1_input = delta.total_input_tokens;
    } else if let Some(ev) = maybe_record_cache_drop(conn, st, target, turn_num, delta)? {
        anomalies.push(ev);
    }

    if let Some(ev) = maybe_record_model_switch(conn, st, target, turn_num, delta)? {
        anomalies.push(ev);
    }

    st.in_tok = st.in_tok.saturating_add(delta.total_input_tokens);
    st.out_tok = st.out_tok.saturating_add(delta.output_tokens);
    st.cache_read = st.cache_read.saturating_add(delta.cache_read_tokens);
    st.cache_creation = st
        .cache_creation
        .saturating_add(delta.cache_creation_tokens);
    if let Some(cost) = delta.reported_cost_usd {
        st.reported_cost = Some(st.reported_cost.unwrap_or(0.0) + cost);
    }
    st.turns_counted = turn_num;
    Ok(())
}

fn maybe_record_cache_drop(
    conn: &Connection,
    st: &mut SessionUsageRow,
    target: &UsageTarget<'_>,
    turn_num: i64,
    delta: &TurnUsageDelta,
) -> Result<Option<RawEvent>> {
    if st.cache_read <= 0 || delta.total_input_tokens <= 0 {
        return Ok(None);
    }
    let uncached_or_write = (delta.total_input_tokens - delta.cache_read_tokens).max(0);
    let hit_pct = (delta.cache_read_tokens as f64 / delta.total_input_tokens as f64) * 100.0;
    if hit_pct >= CACHE_DROP_HIT_PCT_THRESHOLD || uncached_or_write < CACHE_DROP_UNCACHED_MIN {
        return Ok(None);
    }
    st.cache_drops += 1;
    let payload = json!({
        "turn": turn_num,
        "cache_hit_pct": (hit_pct * 10.0).round() / 10.0,
        "uncached_tokens": uncached_or_write,
        "cache_read_tokens": delta.cache_read_tokens,
        "total_input_tokens": delta.total_input_tokens,
        "model": delta.model.as_deref().or(st.last_model.as_deref()),
    })
    .to_string();
    insert_daemon_event_locked(
        conn,
        target.session_id,
        target.project_id,
        target.client,
        "cache_drop",
        &payload,
    )
    .map(Some)
}

fn maybe_record_model_switch(
    conn: &Connection,
    st: &mut SessionUsageRow,
    target: &UsageTarget<'_>,
    turn_num: i64,
    delta: &TurnUsageDelta,
) -> Result<Option<RawEvent>> {
    let Some(next_model) = delta.model.as_deref().filter(|m| !m.is_empty()) else {
        return Ok(None);
    };
    let switched = st
        .last_model
        .as_deref()
        .filter(|prev| *prev != next_model)
        .map(ToOwned::to_owned);
    st.last_model = Some(next_model.to_string());
    let Some(prev_model) = switched else {
        return Ok(None);
    };
    st.model_switches += 1;
    let payload = json!({
        "turn": turn_num,
        "from_model": prev_model,
        "to_model": next_model,
    })
    .to_string();
    insert_daemon_event_locked(
        conn,
        target.session_id,
        target.project_id,
        target.client,
        "model_switch",
        &payload,
    )
    .map(Some)
}
