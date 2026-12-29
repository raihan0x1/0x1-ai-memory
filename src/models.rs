use serde::{Deserialize, Serialize};

pub const RAW_EVENT_STATE_PENDING: &str = "pending";
pub const RAW_EVENT_STATE_DEFERRED: &str = "deferred";
pub const RAW_EVENT_STATE_PROCESSED: &str = "processed";
pub const RAW_EVENT_STATE_FAILED: &str = "failed";
pub const RAW_EVENT_STATE_DISCARDED: &str = "discarded";

pub const RAW_EVENT_DEFER_NO_PROVIDER: &str = "no_provider";
pub const RAW_EVENT_DEFER_BUDGET_EXHAUSTED: &str = "budget_exhausted";
pub const RAW_EVENT_DEFER_LOCAL_ONLY: &str = "local_only";
pub const RAW_EVENT_DEFER_PAUSED: &str = "paused";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub remote_url: Option<String>,
    pub root_paths: Vec<String>,
    pub privacy_mode: String, // "full" | "local_only" | "paused"
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub project_id: String,
    pub source_client: String,
    pub external_session_id: String,
    pub branch: Option<String>,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub last_turn_at: String,
    pub status: String, // "active" | "ended"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawEvent {
    pub id: String,
    pub session_id: String,
    pub project_id: String,
    pub source_client: String,
    pub event_type: String, // "prompt" | "tool_use" | "tool_error" | "turn_stop"
    pub tool_name: Option<String>,
    pub payload_json: String,
    pub state: String,
    pub deferred_reason: Option<String>,
    pub created_at: String,
    pub batch_id: Option<String>,
    pub attempts: i64,
    pub next_attempt_at: Option<String>,
    pub failure_reason: Option<String>,
}

/// A newer memory's claim that one phrase of an older, still active memory no longer holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryCorrection {
    /// The outdated phrase, as written in the older memory.
    pub quote: String,
    /// The current fact.
    pub now: String,
    /// The newer memory the correction came from.
    pub by_memory_id: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Memory {
    pub id: String,
    pub scope: String, // "project" | "global"
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub session_id: Option<String>,
    pub source_client: String, // "claude-code" | "codex" | "antigravity" | "mcp" | "ui"
    pub memory_type: String, // "decision" | "bugfix" | "architecture" | "preference" | "pattern" | "session_summary"
    pub title: String,
    pub summary: String,
    pub content: String,
    pub files: Vec<String>,
    pub tags: Vec<String>,
    pub status: String, // "active" | "pinned" | "superseded" | "archived" | "stale" | "deleted"
    pub superseded_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub corrections: Vec<MemoryCorrection>,
    #[serde(default)]
    pub recall_count: i64,
    #[serde(default)]
    pub last_recalled_at: Option<String>,
    #[serde(default)]
    pub last_recalled_clients: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SearchExplain {
    pub fts_rank: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigram_rank: Option<usize>,
    pub knn_rank: Option<usize>,
    pub knn_distance: Option<f64>,
    pub like_rank: Option<usize>,
    pub model_sig: Option<String>,
    pub pin_boost: f64,
    pub recency_boost: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryHit {
    pub id: String,
    pub scope: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    pub source_client: String,
    pub memory_type: String,
    pub title: String,
    pub summary: String,
    pub status: String,
    pub files: Vec<String>,
    pub tags: Vec<String>,
    #[serde(default)]
    pub superseded_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub corrections: Vec<MemoryCorrection>,
    #[serde(default)]
    pub recall_count: i64,
    #[serde(default)]
    pub last_recalled_at: Option<String>,
    #[serde(default)]
    pub last_recalled_clients: Vec<String>,
    pub updated_at: String,
    pub score: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explain: Option<SearchExplain>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewMemoryInput {
    pub scope: Option<String>,
    pub project_id: Option<String>,
    pub session_id: Option<String>,
    pub source_client: Option<String>,
    pub memory_type: String,
    pub title: String,
    pub summary: String,
    pub content: String,
    pub files: Option<Vec<String>>,
    pub tags: Option<Vec<String>>,
    pub status: Option<String>,
    pub supersedes_id: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateMemoryInput {
    pub status: Option<String>,
    pub title: Option<String>,
    pub summary: Option<String>,
    pub content: Option<String>,
    pub files: Option<Vec<String>>,
    pub tags: Option<Vec<String>>,
    pub superseded_by: Option<String>,
    /// Removes the correction that came from this memory ID.
    #[serde(default)]
    pub dismiss_correction_by: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SearchFilter {
    pub query: Option<String>,
    pub project_id: Option<String>,
    #[serde(skip)]
    pub extra_project_ids: Vec<String>,
    pub scope: Option<String>,
    pub memory_type: Option<String>,
    pub source_client: Option<String>,
    pub tag: Option<String>,
    pub file: Option<String>,
    pub sort: Option<String>,
    pub include_inactive: Option<bool>,
    #[serde(default)]
    pub explain: Option<bool>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

pub const HEAVY_CALL1_TOKENS: i64 = 25_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub project_id: String,
    pub project_name: Option<String>,
    pub source_client: String,
    /// The Host that launched the Client (`t3-code`, `orca`, `terminal`), when known.
    pub host: Option<String>,
    pub branch: Option<String>,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub last_turn_at: String,
    pub status: String,
    pub pending_events: i64,
    #[serde(default)]
    pub deferred_events: i64,
    #[serde(default)]
    pub deferred_reason: Option<String>,
    #[serde(default)]
    pub failed_events: i64,
    #[serde(default)]
    pub failed_reason: Option<String>,
    pub memory_count: i64,
    #[serde(default)]
    pub call1_input_tokens: i64,
    #[serde(default)]
    pub heavy_call1: bool,
    #[serde(default)]
    pub session_input_tokens: i64,
    #[serde(default)]
    pub session_output_tokens: i64,
    #[serde(default)]
    pub session_cache_read_tokens: i64,
    #[serde(default)]
    pub session_cache_creation_tokens: i64,
    #[serde(default)]
    pub session_reported_cost_usd: Option<f64>,
    #[serde(default)]
    pub session_turns_counted: i64,
    #[serde(default)]
    pub cache_drop_count: i64,
    #[serde(default)]
    pub model_switch_count: i64,
    #[serde(default)]
    pub last_model: Option<String>,
    #[serde(default)]
    pub recall_footprint_bytes: i64,
    #[serde(default)]
    pub recall_footprint_tokens: i64,
    #[serde(default)]
    pub recall_skipped_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawEventView {
    pub id: String,
    pub session_id: String,
    pub project_id: String,
    pub project_name: Option<String>,
    pub source_client: String,
    pub event_type: String,
    pub tool_name: Option<String>,
    pub preview: String,
    pub state: String,
    pub deferred_reason: Option<String>,
    #[serde(default)]
    pub failure_reason: Option<String>,
    #[serde(default)]
    pub attempts: i64,
    #[serde(default)]
    pub next_attempt_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphNode {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub scope: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub source_client: String,
    pub memory_type: String,
    pub status: String,
    pub files: Vec<String>,
    pub tags: Vec<String>,
    pub session_id: Option<String>,
    pub superseded_by: Option<String>,
    pub recall_count: i64,
    pub updated_at: String,
    pub degree: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphEdge {
    pub source: String,
    pub target: String,
    pub kind: String, // "supersedes" | "same_file" | "same_session" | "shared_tag" | "semantic_similar"
    pub weight: f64,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryGraphResponse {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    pub total: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NeighborLink {
    pub memory: MemoryHit,
    pub edge_kind: String,
    pub weight: f64,
    pub label: String,
    pub direction: String, // "outgoing" | "incoming" | "undirected"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryContextResponse {
    pub memory: Memory,
    pub timeline: Vec<MemoryHit>,
    pub lineage: Vec<MemoryHit>,
    pub neighbors: Vec<NeighborLink>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BriefingItemBreakdown {
    pub id: String,
    pub title: String,
    pub source_client: String,
    pub memory_type: String,
    pub status: String,
    pub approx_tokens: usize,
    pub included: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BriefingSectionBreakdown {
    pub kind: String, // "pinned" | "project" | "global"
    pub label: String,
    pub tokens: usize,
    pub items: Vec<BriefingItemBreakdown>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContextPreviewDetailed {
    pub briefing: String,
    pub memory_count: usize,
    pub approx_tokens: usize,
    pub token_budget: usize,
    pub archive_approx_tokens: usize,
    pub sections: Vec<BriefingSectionBreakdown>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageEntry {
    pub id: String,
    pub provider: String,
    pub model: String,
    pub operation: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    #[serde(default)]
    pub cache_read_tokens: i64,
    #[serde(default)]
    pub cache_creation_tokens: i64,
    pub estimated_cost_usd: f64,
    #[serde(default = "default_true")]
    pub cost_known: bool,
    pub session_id: Option<String>,
    pub status: String,
    pub error_message: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EmbeddingSigStat {
    pub model_sig: String,
    pub status: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OperationUsageStat {
    pub operation: String,
    pub status: String,
    pub calls: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ClientUsageStat {
    pub client: String,
    pub sessions: i64,
    pub turns: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_creation_tokens: i64,
    pub heavy_call1_sessions: i64,
    pub cache_drop_count: i64,
    pub model_switch_count: i64,
    pub reported_cost_usd: Option<f64>,
    pub recall_footprint_bytes: i64,
    pub recall_footprint_tokens: i64,
    pub recall_skipped_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageSummary {
    pub today_input_tokens: i64,
    pub today_output_tokens: i64,
    #[serde(default)]
    pub today_cache_read_tokens: i64,
    #[serde(default)]
    pub today_cache_creation_tokens: i64,
    pub today_total_tokens: i64,
    pub today_cost_usd: f64,
    #[serde(default)]
    pub today_unpriced_calls: i64,
    pub today_calls: i64,
    pub today_blocked: i64,
    #[serde(default)]
    pub last_30d_total_tokens: i64,
    #[serde(default)]
    pub last_30d_cost_usd: f64,
    #[serde(default)]
    pub last_30d_calls: i64,
    #[serde(default)]
    pub all_time_input_tokens: i64,
    #[serde(default)]
    pub all_time_output_tokens: i64,
    #[serde(default)]
    pub all_time_cache_read_tokens: i64,
    #[serde(default)]
    pub all_time_cache_creation_tokens: i64,
    #[serde(default)]
    pub all_time_total_tokens: i64,
    #[serde(default)]
    pub all_time_cost_usd: f64,
    #[serde(default)]
    pub all_time_calls: i64,
    #[serde(default)]
    pub first_usage_at: Option<String>,
    pub total_memories: i64,
    pub total_projects: i64,
    pub pending_raw_events: i64,
    #[serde(default)]
    pub deferred_raw_events: i64,
    #[serde(default)]
    pub deferred_reason: Option<String>,
    #[serde(default)]
    pub failed_raw_events: i64,
    #[serde(default)]
    pub failed_reason: Option<String>,
    #[serde(default)]
    pub total_recalls: i64,
    #[serde(default)]
    pub active_sessions: i64,
    #[serde(default)]
    pub local_only_projects: i64,
    #[serde(default)]
    pub embeddings_by_sig: Vec<EmbeddingSigStat>,
    #[serde(default)]
    pub today_usage_by_op: Vec<OperationUsageStat>,
    #[serde(default)]
    pub client_usage_by_client: Vec<ClientUsageStat>,
    pub daily_token_cap: i64,
    pub daily_cost_cap_usd: f64,
    pub budget_exhausted: bool,
    pub active_provider: String,
    pub active_model: String,
    pub embedding_status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderBalanceView {
    pub provider: String,
    pub supported: bool,
    pub source: Option<String>,
    pub currency: String,
    pub key_usage_total_usd: Option<f64>,
    pub key_usage_daily_usd: Option<f64>,
    pub key_usage_weekly_usd: Option<f64>,
    pub key_usage_monthly_usd: Option<f64>,
    pub limit_usd: Option<f64>,
    pub limit_remaining_usd: Option<f64>,
    pub limit_reset: Option<String>,
    pub account_balance: Option<f64>,
    pub granted_balance: Option<f64>,
    pub topped_up_balance: Option<f64>,
    pub is_available: Option<bool>,
    pub note: Option<String>,
    pub fetched_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientConnection {
    pub client_id: String,
    pub display_name: String,
    pub detected: bool,
    pub connected: bool,
    #[serde(default)]
    pub configured_port: Option<u16>,
    #[serde(default)]
    pub port_mismatch: bool,
    pub needs_manual_step: bool,
    pub manual_step_hint: Option<String>,
    pub config_paths: Vec<String>,
    pub config_backup_path: Option<String>,
    pub last_heartbeat_at: Option<String>,
    pub last_event_at: Option<String>,
    pub status_note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamEvent {
    pub kind: String, // "memory_created" | "memory_updated" | "memory_deleted" | "raw_event" | "usage_recorded" | "connection_changed"
    pub timestamp: String,
    pub payload: serde_json::Value,
}

pub fn normalize_memory_type(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "decision" | "decisions" => "decision",
        "bugfix" | "bug" | "fix" => "bugfix",
        "architecture" | "arch" | "design" => "architecture",
        "preference" | "pref" | "style" | "convention" => "preference",
        "pattern" | "gotcha" | "discovery" => "pattern",
        "session_summary" | "summary" => "session_summary",
        _ => "pattern",
    }
}

pub fn normalize_scope(raw: Option<&str>, project_id: Option<&str>) -> &'static str {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("global") => "global",
        Some("project") => "project",
        _ => {
            if project_id.is_some() {
                "project"
            } else {
                "global"
            }
        }
    }
}

pub fn normalize_status(raw: Option<&str>) -> &'static str {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("pinned") => "pinned",
        Some("superseded") => "superseded",
        Some("archived") => "archived",
        Some("stale") => "stale",
        Some("deleted") => "deleted",
        _ => "active",
    }
}

pub fn normalize_privacy_mode(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "local_only" | "local-only" | "local" => "local_only",
        "paused" | "pause" | "off" => "paused",
        _ => "full",
    }
}

pub fn normalize_client_id(raw: &str) -> &'static str {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return "mcp";
    }
    if lower == "claude" || lower.starts_with("claude-") || lower.starts_with("claude_") {
        return "claude-code";
    }
    if lower == "codex" || lower.starts_with("codex-") || lower.starts_with("codex_") {
        return "codex";
    }
    if lower == "antigravity"
        || lower.starts_with("antigravity-")
        || lower == "agy"
        || lower == "gemini"
    {
        return "antigravity";
    }
    if lower == "opencode"
        || lower.starts_with("opencode-")
        || lower.starts_with("opencode_")
        || lower.starts_with("opencode/")
    {
        return "opencode";
    }
    if lower == "ui" || lower == "user" {
        return "ui";
    }
    // Unrecognised MCP callers (often a bare User-Agent such as go-http-client) share one bucket.
    "mcp"
}

pub fn normalize_client(raw: Option<&str>) -> String {
    raw.map(normalize_client_id).unwrap_or("mcp").into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_mcp_client_names_to_canonical_ids() {
        assert_eq!(normalize_client(Some("codex-mcp-client")), "codex");
        assert_eq!(normalize_client(Some("antigravity-client")), "antigravity");
        assert_eq!(normalize_client(Some("claude-code/1.2.3")), "claude-code");
        assert_eq!(normalize_client(Some("opencode/1.19.6")), "opencode");
        assert_eq!(normalize_client(Some("OpenCode")), "opencode");
        assert_eq!(normalize_client(Some("Go-http-client/1.1")), "mcp");
        assert_eq!(normalize_client(Some("t3-code")), "mcp");
        assert_eq!(normalize_client(None), "mcp");
    }
}
