export interface Project {
  id: string;
  name: string;
  remote_url: string | null;
  root_paths: string[];
  privacy_mode: 'full' | 'local_only' | 'paused';
  created_at: string;
  updated_at: string;
}

export interface MemoryCorrection {
  quote: string;
  now: string;
  by_memory_id: string;
  created_at: string;
}

export interface MemoryHit {
  id: string;
  scope: 'project' | 'global';
  project_id: string | null;
  project_name: string | null;
  session_id: string | null;
  source_client: string;
  memory_type: string;
  title: string;
  summary: string;
  status: 'active' | 'pinned' | 'superseded' | 'archived';
  files: string[];
  tags: string[];
  superseded_by: string | null;
  corrections?: MemoryCorrection[];
  recall_count: number;
  last_recalled_at: string | null;
  last_recalled_clients: string[];
  updated_at: string;
  score: number;
}

export interface MemoryDetail extends MemoryHit {
  content: string;
  created_at: string;
}

export interface SessionSummary {
  id: string;
  project_id: string;
  project_name: string | null;
  source_client: string;
  host: 't3-code' | 'orca' | 'terminal' | null;
  branch: string | null;
  started_at: string;
  ended_at: string | null;
  last_turn_at: string;
  status: 'active' | 'idle' | 'ended';
  pending_events: number;
  deferred_events?: number;
  deferred_reason?: string | null;
  failed_events?: number;
  failed_reason?: string | null;
  memory_count: number;
  call1_input_tokens?: number;
  heavy_call1?: boolean;
  session_input_tokens?: number;
  session_output_tokens?: number;
  session_cache_read_tokens?: number;
  session_cache_creation_tokens?: number;
  session_reported_cost_usd?: number | null;
  session_turns_counted?: number;
  cache_drop_count?: number;
  model_switch_count?: number;
  last_model?: string | null;
  recall_footprint_bytes?: number;
  recall_footprint_tokens?: number;
  recall_skipped_count?: number;
}

export interface ClientUsageStat {
  client: string;
  sessions: number;
  turns: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_creation_tokens: number;
  heavy_call1_sessions: number;
  cache_drop_count: number;
  model_switch_count: number;
  reported_cost_usd: number | null;
  recall_footprint_bytes: number;
  recall_footprint_tokens: number;
  recall_skipped_count: number;
}

export interface RawEventView {
  id: string;
  session_id: string;
  project_id: string;
  project_name: string | null;
  source_client: string;
  event_type: string;
  tool_name: string | null;
  preview: string;
  state: string;
  deferred_reason?: string | null;
  failure_reason?: string | null;
  attempts?: number;
  next_attempt_at?: string | null;
  created_at: string;
}

export type GraphEdgeKind =
  | 'supersedes'
  | 'same_file'
  | 'same_session'
  | 'shared_tag'
  | 'semantic_similar';

export interface GraphNode {
  id: string;
  title: string;
  summary: string;
  scope: 'project' | 'global';
  project_id: string | null;
  project_name: string | null;
  source_client: string;
  memory_type: string;
  status: 'active' | 'pinned' | 'superseded' | 'archived';
  files: string[];
  tags: string[];
  session_id: string | null;
  superseded_by: string | null;
  recall_count: number;
  updated_at: string;
  degree: number;
}

export interface GraphEdge {
  source: string;
  target: string;
  kind: GraphEdgeKind;
  weight: number;
  label: string;
}

export interface MemoryGraphResponse {
  nodes: GraphNode[];
  edges: GraphEdge[];
  total: number;
}

export interface NeighborLink {
  memory: MemoryHit;
  edge_kind: GraphEdgeKind;
  weight: number;
  label: string;
  direction: 'outgoing' | 'incoming' | 'undirected';
}

export interface MemoryContextResponse {
  memory: MemoryDetail;
  timeline: MemoryHit[];
  lineage: MemoryHit[];
  neighbors: NeighborLink[];
}

export interface UsageSummary {
  today_input_tokens: number;
  today_output_tokens: number;
  today_cache_read_tokens?: number;
  today_cache_creation_tokens?: number;
  today_total_tokens: number;
  today_cost_usd: number;
  today_unpriced_calls?: number;
  today_calls: number;
  today_blocked: number;
  last_30d_total_tokens?: number;
  last_30d_cost_usd?: number;
  last_30d_calls?: number;
  all_time_input_tokens?: number;
  all_time_output_tokens?: number;
  all_time_cache_read_tokens?: number;
  all_time_cache_creation_tokens?: number;
  all_time_total_tokens?: number;
  all_time_cost_usd?: number;
  all_time_calls?: number;
  first_usage_at?: string | null;
  total_memories: number;
  total_projects: number;
  pending_raw_events: number;
  deferred_raw_events?: number;
  deferred_reason?: string | null;
  failed_raw_events?: number;
  failed_reason?: string | null;
  total_recalls?: number;
  active_sessions?: number;
  client_usage_by_client?: ClientUsageStat[];
  daily_token_cap: number;
  daily_cost_cap_usd: number;
  budget_exhausted: boolean;
  active_provider: string;
  active_model: string;
  embedding_status: string;
}

export interface ProviderBalanceView {
  provider: string;
  supported: boolean;
  source: string | null;
  currency: string;
  key_usage_total_usd: number | null;
  key_usage_daily_usd: number | null;
  key_usage_weekly_usd: number | null;
  key_usage_monthly_usd: number | null;
  limit_usd: number | null;
  limit_remaining_usd: number | null;
  limit_reset: string | null;
  account_balance: number | null;
  granted_balance: number | null;
  topped_up_balance: number | null;
  is_available: boolean | null;
  note: string | null;
  fetched_at: string;
}

export interface UsageEntry {
  id: string;
  provider: string;
  model: string;
  operation: string;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens?: number;
  cache_creation_tokens?: number;
  estimated_cost_usd: number;
  cost_known?: boolean;
  session_id: string | null;
  status: string;
  error_message: string | null;
  created_at: string;
}

export interface ClientConnection {
  client_id: string;
  display_name: string;
  detected: boolean;
  connected: boolean;
  configured_port: number | null;
  port_mismatch: boolean;
  needs_manual_step: boolean;
  manual_step_hint: string | null;
  config_paths: string[];
  config_backup_path: string | null;
  last_heartbeat_at: string | null;
  last_event_at: string | null;
  status_note: string;
}

export interface ConnectionPreview {
  client_id: string;
  display_name: string;
  target_files: string[];
  summary: string;
  diff_preview: string;
  manual_step_hint: string | null;
}

export interface UniversalMcpSnippets {
  streamable_http_url: string;
  json_http: string;
  toml_http: string;
  json_stdio: string;
}

export interface SettingsView {
  provider: string;
  model: string;
  base_url: string;
  api_key_masked: string;
  has_api_key: boolean;
  daily_token_cap: number;
  daily_cost_cap_usd: number;
  session_start_token_budget: number;
  embedding_mode: string;
  embedding_model: string;
  embedding_base_url: string;
  embedding_api_key_masked: string;
  has_embedding_api_key: boolean;
  raw_event_retention_days: number;
  distill_idle_seconds: number;
  onboarding_completed: boolean;
  auto_update_check: boolean;
  zero_silent_fallback: boolean;
}

export interface ReleaseInfo {
  tag_name: string;
  version: string;
  name: string;
  body: string;
  html_url: string;
  published_at: string | null;
}

export interface SelfUpdateCapability {
  supported: boolean;
  reason: string | null;
  install_kind: 'npx' | 'binary' | 'dev_build' | 'unsupported_platform';
  manual_command: string;
  asset_name: string | null;
}

export interface UpdateRuntimeState {
  in_progress: boolean;
  stage:
    | 'idle'
    | 'downloading'
    | 'verifying'
    | 'extracting'
    | 'smoke_testing'
    | 'replacing'
    | 'restarting'
    | 'error';
  target_version: string | null;
  error: string | null;
}

export interface WhatsNewInfo {
  should_show: boolean;
  version: string;
  previous_version: string | null;
  title: string;
  body: string | null;
  html_url: string;
  compare_url: string | null;
}

export interface UpdateStatusResponse {
  current_version: string;
  auto_check_enabled: boolean;
  last_checked_at: string | null;
  check_error: string | null;
  update_available: boolean;
  dismissed_version: string | null;
  latest_release: ReleaseInfo | null;
  capability: SelfUpdateCapability;
  runtime: UpdateRuntimeState;
  whats_new: WhatsNewInfo;
}

export interface AutoStartStatus {
  supported: boolean;
  enabled: boolean;
  platform: 'macos' | 'linux' | 'windows' | 'unsupported';
  service_path: string | null;
  note: string;
}

export interface DaemonInfo {
  running: boolean;
  pid: number;
  port: number;
  version: string;
  mcp_url: string;
  data_dir: string;
  log_path: string;
  autostart: AutoStartStatus;
}

export interface ConnectionTestResult {
  ok: boolean;
  provider: string;
  model: string;
  latency_ms: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens?: number;
  cache_creation_tokens?: number;
  estimated_cost_usd: number;
  cost_known?: boolean;
  status: 'ok' | 'error' | 'budget_blocked';
  message: string;
}

export interface BriefingItemBreakdown {
  id: string;
  title: string;
  source_client: string;
  memory_type: string;
  status: string;
  approx_tokens: number;
  included: boolean;
}

export interface BriefingSectionBreakdown {
  kind: 'pinned' | 'project' | 'global';
  label: string;
  tokens: number;
  items: BriefingItemBreakdown[];
}

export interface ContextPreviewResponse {
  briefing: string;
  memory_count: number;
  approx_tokens: number;
  token_budget: number;
  archive_approx_tokens: number;
  sections: BriefingSectionBreakdown[];
}

export interface BackupFileInfo {
  filename: string;
  path: string;
  kind: string;
  size_bytes: number;
  created_at: string;
}

export interface BackupsResponse {
  backups_dir: string;
  backups: BackupFileInfo[];
}

export interface BackupRunResult {
  backup: BackupFileInfo;
  pruned: number;
}

export interface ImportReport {
  dry_run: boolean;
  backup_path: string | null;
  projects_matched: number;
  projects_updated_remote?: number;
  projects_created: number;
  memories_inserted: number;
  memories_updated: number;
  memories_skipped_older: number;
  memories_tombstoned: number;
  recall_stats_merged: number;
  corrections_merged: number;
  embeddings_queued_hint: number;
  unmapped_local_projects: string[];
}

export interface SyncConfig {
  enabled: boolean;
  vault_dir: string;
  remote_url: string;
  branch: string;
  include_recall_stats: boolean;
  encryption_enabled: boolean;
  encryption_key_path: string;
  encryption_recipient: string | null;
  last_sync_at: string | null;
  last_sync_status: string | null;
  last_sync_message: string | null;
}

export interface SyncStatusResponse {
  config: SyncConfig;
  vault_exists: boolean;
  vault_project_files: number;
  vault_memory_files: number;
  vault_encrypted_files: number;
  key_exists: boolean;
  key_public: string | null;
  git_initialized: boolean;
  git_branch: string | null;
}

export interface SyncRunReport {
  dry_run: boolean;
  pulled: boolean;
  pushed: boolean;
  encrypted: boolean;
  import_report: ImportReport | null;
  files_written: number;
  files_unchanged: number;
  files_removed: number;
  git_committed: boolean;
  git_pushed: boolean;
  message: string;
}

export interface VaultVerifyReport {
  ok: boolean;
  manifest_present: boolean;
  encrypted: boolean;
  key_present: boolean;
  projects_checked: number;
  memories_checked: number;
  decryption_errors: number;
  parse_errors: number;
  secret_leaks: number;
  private_project_leaks: number;
  issues: string[];
}

export interface GeneratedAgeKey {
  key_path: string;
  public_key: string;
  secret_key: string;
}

export interface ReviewMemorySummary {
  id: string;
  scope: 'project' | 'global';
  project_id: string | null;
  project_name: string | null;
  source_client: string;
  memory_type: string;
  status: 'active' | 'pinned' | 'superseded' | 'archived';
  title: string;
  summary: string;
  recall_count: number;
  updated_at: string;
}

export interface ReviewCorrectionItem {
  memory: ReviewMemorySummary;
  other: ReviewMemorySummary;
  quote: string;
  now: string;
  corrected_at: string;
}

export interface ReviewDuplicateItem {
  reason: 'matching_text' | 'same_title';
  project_id: string | null;
  project_name: string | null;
  memory: ReviewMemorySummary;
  other: ReviewMemorySummary;
}

export interface ReviewPromptExample {
  session_id: string;
  event_id: string;
  at: string;
  client: string;
  excerpt: string;
}

export interface ReviewPromptPattern {
  fingerprint: string;
  project_id: string;
  project_name: string | null;
  session_count: number;
  suggested_title: string;
  examples: ReviewPromptExample[];
  related: ReviewMemorySummary[];
}

export interface ReviewFeedbackItem {
  fingerprint: string;
  project_id: string;
  project_name: string | null;
  session_id: string;
  event_id: string;
  at: string;
  client: string;
  excerpt: string;
  suggested_title: string;
}

export interface ReviewCounts {
  corrections: number;
  duplicates: number;
  recurring_prompts: number;
  feedback: number;
  total_attention: number;
  total_all: number;
  dismissed_count: number;
}

export interface ReviewReport {
  project_id: string | null;
  scanned_memories: number;
  scanned_prompts: number;
  more_prompts: boolean;
  counts: ReviewCounts;
  corrections: ReviewCorrectionItem[];
  duplicates: ReviewDuplicateItem[];
  recurring_prompts: ReviewPromptPattern[];
  feedback: ReviewFeedbackItem[];
}
