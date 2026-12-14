use crate::db::MemoryDb;
use crate::models::StreamEvent;
use serde_json::Value;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::PathBuf;
use tokio::sync::broadcast;

/// Fixed anomaly thresholds (ADR-0005).
pub const CACHE_DROP_HIT_PCT_THRESHOLD: f64 = 50.0;
pub const CACHE_DROP_UNCACHED_MIN: i64 = 10_000;

/// Cap single-hook tail read to 16 MiB so a giant transcript never stalls hook latency.
const MAX_TAIL_READ_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TurnUsageDelta {
    /// Canonical total input tokens for this turn (inclusive of cache_read + cache_creation).
    pub total_input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_creation_tokens: i64,
    /// Only populated when the Client reports cost directly (e.g. OpenCode `info.cost`).
    pub reported_cost_usd: Option<f64>,
    pub model: Option<String>,
    /// Optional cumulative `(input_tokens, output_tokens)` reported alongside a Codex turn delta,
    /// used to suppress duplicate snapshots emitted across consecutive `Stop`/`SessionEnd` hooks.
    pub cumulative_totals: Option<(i64, i64)>,
}

impl TurnUsageDelta {
    pub fn has_usage(&self) -> bool {
        self.total_input_tokens > 0
            || self.output_tokens > 0
            || self.cache_read_tokens > 0
            || self.cache_creation_tokens > 0
    }
}

/// Passively captures Client Session Usage on Turn End (`Stop` / `SessionEnd`).
/// Strictly fail-open: missing files, unreadable paths, or unknown JSON shapes never break hooks.
pub async fn ingest_turn_usage(
    client: &str,
    session_id: &str,
    project_id: &str,
    payload: &Value,
    db: &MemoryDb,
    events_tx: &broadcast::Sender<StreamEvent>,
) {
    let inband = parse_inband_usage_turns(payload);
    if !inband.is_empty() {
        apply_and_broadcast(db, events_tx, session_id, project_id, client, &inband, None);
        return;
    }

    let Some(path) = extract_transcript_path(payload) else {
        return;
    };
    let start_offset = db
        .get_session_transcript_offset(session_id)
        .unwrap_or(0)
        .max(0);
    let client_owned = client.to_string();
    let Ok((deltas, new_offset)) = tokio::task::spawn_blocking(move || {
        read_transcript_delta_sync(&client_owned, &path, start_offset)
    })
    .await
    else {
        return;
    };

    if deltas.is_empty() && new_offset == start_offset {
        return;
    }
    apply_and_broadcast(
        db,
        events_tx,
        session_id,
        project_id,
        client,
        &deltas,
        Some(new_offset),
    );
}

fn apply_and_broadcast(
    db: &MemoryDb,
    events_tx: &broadcast::Sender<StreamEvent>,
    session_id: &str,
    project_id: &str,
    client: &str,
    deltas: &[TurnUsageDelta],
    new_offset: Option<i64>,
) {
    if let Ok(anomalies) =
        db.apply_client_usage_deltas(session_id, project_id, client, deltas, new_offset)
    {
        for ev in anomalies {
            let _ = events_tx.send(crate::db::raw_event_stream_event(&ev));
        }
    }
}

pub fn extract_transcript_path(payload: &Value) -> Option<PathBuf> {
    payload
        .get("transcript_path")
        .or_else(|| payload.get("transcriptPath"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

pub fn parse_inband_usage_turns(payload: &Value) -> Vec<TurnUsageDelta> {
    payload
        .get("ox1_usage_turns")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(parse_inband_turn_obj).collect())
        .unwrap_or_default()
}

fn parse_inband_turn_obj(v: &Value) -> Option<TurnUsageDelta> {
    let obj = v.as_object()?;
    let raw_in = nonneg_i64(obj.get("input_tokens"));
    let cache_read = nonneg_i64(obj.get("cache_read_tokens"));
    let cache_creation = nonneg_i64(obj.get("cache_creation_tokens"));
    let out = nonneg_i64(obj.get("output_tokens"));
    let reasoning = nonneg_i64(obj.get("reasoning_tokens"));
    let total_input = raw_in
        .saturating_add(cache_read)
        .saturating_add(cache_creation);
    let output_tokens = out.saturating_add(reasoning);
    let reported_cost_usd = obj
        .get("cost_usd")
        .and_then(|c| c.as_f64())
        .filter(|c| c.is_finite() && *c >= 0.0);
    let model = non_empty_str(obj.get("model"));

    let delta = TurnUsageDelta {
        total_input_tokens: total_input,
        output_tokens,
        cache_read_tokens: cache_read,
        cache_creation_tokens: cache_creation,
        reported_cost_usd,
        model,
        cumulative_totals: None,
    };
    delta.has_usage().then_some(delta)
}

fn read_complete_lines_bounded(reader: &mut BufReader<File>, offset: &mut u64) -> Vec<String> {
    let mut lines = Vec::new();
    let mut bytes_read: usize = 0;
    let mut buf = Vec::new();
    while bytes_read < MAX_TAIL_READ_BYTES {
        buf.clear();
        let Ok(n) = reader.read_until(b'\n', &mut buf) else {
            break;
        };
        // Stop at EOF or an incomplete trailing line so concurrent client writes aren't dropped.
        if n == 0 || !buf.ends_with(b"\n") {
            break;
        }
        *offset = offset.saturating_add(n as u64);
        bytes_read = bytes_read.saturating_add(n);
        if let Ok(line) = std::str::from_utf8(&buf) {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                lines.push(trimmed.to_string());
            }
        }
    }
    lines
}

fn read_transcript_delta_sync(
    client: &str,
    path: &std::path::Path,
    start_offset: i64,
) -> (Vec<TurnUsageDelta>, i64) {
    let Ok(mut file) = File::open(path) else {
        return (Vec::new(), start_offset);
    };
    let Ok(meta) = file.metadata() else {
        return (Vec::new(), start_offset);
    };
    let file_len = meta.len();
    let mut offset = if start_offset < 0 || (start_offset as u64) > file_len {
        0u64
    } else {
        start_offset as u64
    };
    if offset == file_len || file.seek(SeekFrom::Start(offset)).is_err() {
        return (Vec::new(), offset as i64);
    }

    let mut reader = BufReader::new(file);
    let lines = read_complete_lines_bounded(&mut reader, &mut offset);
    let deltas = match client {
        "claude-code" => parse_claude_lines(&lines),
        "codex" => parse_codex_lines(&lines),
        "antigravity" => parse_antigravity_lines(&lines),
        _ => Vec::new(),
    };
    (deltas, offset as i64)
}

fn parse_claude_line(line: &str) -> Option<(Option<String>, TurnUsageDelta)> {
    let v = serde_json::from_str::<Value>(line).ok()?;
    if v.get("type").and_then(|t| t.as_str()) != Some("assistant") {
        return None;
    }
    let msg = v.get("message")?;
    let usage = msg.get("usage")?;
    let uncached = nonneg_i64(usage.get("input_tokens"));
    let cache_read = nonneg_i64(usage.get("cache_read_input_tokens"));
    let cache_creation = nonneg_i64(usage.get("cache_creation_input_tokens"));
    let output = nonneg_i64(usage.get("output_tokens"));
    let delta = TurnUsageDelta {
        total_input_tokens: uncached
            .saturating_add(cache_read)
            .saturating_add(cache_creation),
        output_tokens: output,
        cache_read_tokens: cache_read,
        cache_creation_tokens: cache_creation,
        reported_cost_usd: None,
        model: non_empty_str(msg.get("model")),
        cumulative_totals: None,
    };
    if !delta.has_usage() {
        return None;
    }
    let req_key = non_empty_str(
        v.get("requestId")
            .or_else(|| v.get("request_id"))
            .or_else(|| msg.get("id")),
    );
    Some((req_key, delta))
}

fn parse_claude_lines(lines: &[String]) -> Vec<TurnUsageDelta> {
    let mut ordered_deltas: Vec<TurnUsageDelta> = Vec::new();
    let mut by_request_id: HashMap<String, usize> = HashMap::new();

    for line in lines {
        let Some((req_key, delta)) = parse_claude_line(line) else {
            continue;
        };
        if let Some(key) = req_key {
            if let Some(&idx) = by_request_id.get(&key) {
                ordered_deltas[idx] = delta;
            } else {
                by_request_id.insert(key, ordered_deltas.len());
                ordered_deltas.push(delta);
            }
        } else {
            ordered_deltas.push(delta);
        }
    }

    ordered_deltas
}

fn parse_codex_token_count(
    payload: &Value,
    current_model: &mut Option<String>,
    last_total_sig: &mut Option<(i64, i64, i64)>,
) -> Option<TurnUsageDelta> {
    if payload.get("type").and_then(|t| t.as_str()) != Some("token_count") {
        return None;
    }
    let info = payload.get("info")?.as_object()?;
    if let Some(m) = non_empty_str(info.get("model")) {
        *current_model = Some(m);
    }
    let mut cumulative_totals = None;
    if let Some(tot) = info.get("total_token_usage") {
        let cum_in = nonneg_i64(tot.get("input_tokens"));
        let cum_out = nonneg_i64(tot.get("output_tokens"));
        let sig = (cum_in, cum_out, nonneg_i64(tot.get("cached_input_tokens")));
        if *last_total_sig == Some(sig) {
            return None;
        }
        *last_total_sig = Some(sig);
        cumulative_totals = Some((cum_in, cum_out));
    }
    // Never fall back to cumulative `total_token_usage` as a per-turn delta (fail open instead).
    let u = info.get("last_token_usage")?;
    let raw_in = nonneg_i64(u.get("input_tokens"));
    let cache_read = nonneg_i64(
        u.get("cached_input_tokens")
            .or_else(|| u.get("cache_read_input_tokens")),
    );
    let cache_creation = nonneg_i64(
        u.get("cache_write_input_tokens")
            .or_else(|| u.get("cache_creation_input_tokens")),
    );
    let out = nonneg_i64(u.get("output_tokens"));
    let reasoning = nonneg_i64(u.get("reasoning_output_tokens"));
    let reported_total = nonneg_i64(u.get("total_tokens"));
    let output_tokens = if reasoning > 0
        && (out == 0 || reported_total == raw_in.saturating_add(out).saturating_add(reasoning))
    {
        out.saturating_add(reasoning)
    } else {
        out
    };
    let delta = TurnUsageDelta {
        total_input_tokens: raw_in.max(cache_read.saturating_add(cache_creation)),
        output_tokens,
        cache_read_tokens: cache_read,
        cache_creation_tokens: cache_creation,
        reported_cost_usd: None,
        model: current_model.clone(),
        cumulative_totals,
    };
    delta.has_usage().then_some(delta)
}

fn parse_codex_lines(lines: &[String]) -> Vec<TurnUsageDelta> {
    let mut deltas = Vec::new();
    let mut current_model: Option<String> = None;
    let mut last_total_sig: Option<(i64, i64, i64)> = None;

    for line in lines {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(payload) = v.get("payload") else {
            continue;
        };
        match v.get("type").and_then(|t| t.as_str()) {
            Some("turn_context") => {
                if let Some(m) = non_empty_str(payload.get("model")) {
                    current_model = Some(m);
                }
            }
            Some("event_msg") => {
                if let Some(delta) =
                    parse_codex_token_count(payload, &mut current_model, &mut last_total_sig)
                {
                    deltas.push(delta);
                }
            }
            _ => {}
        }
    }

    deltas
}

fn parse_antigravity_lines(lines: &[String]) -> Vec<TurnUsageDelta> {
    let mut deltas = Vec::new();
    for line in lines {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let row_type = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
        if row_type != "PLANNER_RESPONSE" && v.get("input_tokens").is_none() {
            continue;
        }
        let uncached = nonneg_i64(v.get("input_tokens"));
        let cache_read = nonneg_i64(
            v.get("cache_read_tokens")
                .or_else(|| v.get("cached_tokens")),
        );
        let cache_creation = nonneg_i64(v.get("cache_creation_tokens"));
        let output = nonneg_i64(v.get("output_tokens"));
        let delta = TurnUsageDelta {
            total_input_tokens: uncached
                .saturating_add(cache_read)
                .saturating_add(cache_creation),
            output_tokens: output,
            cache_read_tokens: cache_read,
            cache_creation_tokens: cache_creation,
            reported_cost_usd: None,
            model: non_empty_str(v.get("model").or_else(|| v.get("modelName"))),
            cumulative_totals: None,
        };
        if delta.has_usage() {
            deltas.push(delta);
        }
    }
    deltas
}

fn nonneg_i64(v: Option<&Value>) -> i64 {
    v.and_then(|x| x.as_i64()).unwrap_or(0).max(0)
}

fn non_empty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}
