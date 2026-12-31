import assert from 'node:assert/strict';
import test from 'node:test';
import {
  cacheHitPercent,
  formatCacheTokens,
  formatClientHealthMeta,
  formatCompactTokens,
  formatRecallFootprint,
  sessionAnomalyBadges,
  sessionCacheHitPercent,
} from '../src/controllers/clientUsageModel.ts';
import {
  applyProviderPreset,
  computeEnginePatch,
  effectiveBaseUrl,
  effectiveEmbeddingBaseUrl,
  settingsToEngineDraft,
  validateEngineDraft,
} from '../src/controllers/engineModel.ts';
import {
  draftFromFeedbackItem,
  draftFromPromptPattern,
  hasAnyReviewItems,
  reviewBadgeCount,
  validatePromoteDraft,
} from '../src/controllers/reviewModel.ts';
import {
  aggregateTail,
  computeBudgetMeter,
  deferredReasonLabel,
  groupMemories,
  mergeOlderTail,
  pickDefaultTargetProject,
} from '../src/controllers/streamModel.ts';

test('reviewModel counts high-signal badge items and builds valid memory drafts', () => {
  const emptyReport = {
    project_id: null,
    scanned_memories: 10,
    scanned_prompts: 20,
    more_prompts: false,
    counts: {
      corrections: 0,
      duplicates: 0,
      recurring_prompts: 0,
      feedback: 0,
      total_attention: 0,
      total_all: 0,
      dismissed_count: 0,
    },
    corrections: [],
    duplicates: [],
    recurring_prompts: [],
    feedback: [],
  };
  assert.equal(reviewBadgeCount(null), 0);
  assert.equal(reviewBadgeCount(emptyReport), 0);
  assert.equal(hasAnyReviewItems(emptyReport), false);

  const pattern = {
    fingerprint: 'pat_abc123',
    project_id: 'proj_1',
    project_name: 'hanster',
    session_count: 3,
    suggested_title: 'Always run check-suite before pushing',
    examples: [
      {
        session_id: 's1',
        event_id: 'e1',
        at: '2026-12-31T10:00:00Z',
        client: 'codex',
        excerpt: 'Always run check-suite before pushing',
      },
    ],
    related: [],
  };
  const draft = draftFromPromptPattern(pattern);
  assert.equal(draft.project_id, 'proj_1');
  assert.equal(draft.memory_type, 'preference');
  assert.equal(validatePromoteDraft(draft), null);
  assert.ok(draft.content.includes('3 sessions'));

  const fbDraft = draftFromFeedbackItem({
    fingerprint: 'fb_999',
    project_id: 'proj_1',
    project_name: 'hanster',
    session_id: 's2',
    event_id: 'e2',
    at: '2026-12-31T11:00:00Z',
    client: 'antigravity',
    excerpt: 'Jangan push langsung ke main',
    suggested_title: 'Jangan push langsung ke main',
  });
  assert.equal(validatePromoteDraft(fbDraft), null);
  assert.ok(validatePromoteDraft({ ...fbDraft, title: '   ' }) !== null);
});

test('deferred reasons use the lifecycle vocabulary', () => {
  assert.equal(deferredReasonLabel('no_provider'), 'No provider configured');
  assert.equal(deferredReasonLabel('budget_exhausted'), 'Daily budget reached');
  assert.equal(deferredReasonLabel('local_only'), 'Local-only project');
  assert.equal(deferredReasonLabel('paused'), 'Project paused');
  assert.equal(deferredReasonLabel(null), 'Waiting for the condition to clear');
});

test('aggregateTail never collapses failed tool events into pending ones', () => {
  const rows = aggregateTail([
    makeRawEvent({ id: 'ev_2', state: 'pending' }),
    makeRawEvent({ id: 'ev_1', state: 'failed', failure_reason: 'HTTP 503' }),
  ]);
  assert.equal(rows.length, 2);
  assert.equal(rows[1].item.state, 'failed');
  assert.equal(rows[1].item.failure_reason, 'HTTP 503');
});

function makeRawEvent(overrides = {}) {
  return {
    id: 'ev_1',
    session_id: 'sess_1',
    project_id: 'proj_1',
    project_name: '0x1-memory',
    source_client: 'codex',
    event_type: 'tool_use',
    tool_name: 'run_command',
    preview: 'cargo test',
    state: 'pending',
    deferred_reason: null,
    created_at: '2026-12-01T10:00:00Z',
    ...overrides,
  };
}

function makeMemory(overrides = {}) {
  return {
    id: 'mem_1',
    scope: 'project',
    project_id: 'proj_1',
    project_name: '0x1-memory',
    session_id: 'sess_1',
    source_client: 'codex',
    memory_type: 'decision',
    title: 'Use sqlite-vec',
    summary: 'Single binary storage',
    status: 'active',
    files: [],
    tags: [],
    superseded_by: null,
    recall_count: 0,
    last_recalled_at: null,
    last_recalled_clients: [],
    updated_at: '2026-12-01T10:00:00Z',
    score: 1,
    ...overrides,
  };
}

function makeSettings(overrides = {}) {
  return {
    provider: 'openrouter',
    model: 'google/gemini-2.5-flash-lite',
    base_url: 'https://openrouter.ai/api/v1/',
    api_key_masked: 'sk-...123',
    has_api_key: true,
    daily_token_cap: 250000,
    daily_cost_cap_usd: 0.5,
    session_start_token_budget: 450,
    embedding_mode: 'local_onnx',
    embedding_model: 'all-MiniLM-L6-v2',
    embedding_base_url: '',
    embedding_api_key_masked: '',
    has_embedding_api_key: false,
    raw_event_retention_days: 14,
    distill_idle_seconds: 120,
    onboarding_completed: true,
    auto_update_check: true,
    zero_silent_fallback: true,
    ...overrides,
  };
}

test('aggregateTail collapses consecutive identical tool events per session', () => {
  const rows = aggregateTail([
    makeRawEvent({ id: 'e1', session_id: 's1', event_type: 'tool_use', tool_name: 'edit_file' }),
    makeRawEvent({ id: 'e2', session_id: 's1', event_type: 'tool_use', tool_name: 'edit_file' }),
    makeRawEvent({ id: 'e3', session_id: 's1', event_type: 'tool_use', tool_name: 'run_command' }),
    makeRawEvent({ id: 'e4', session_id: 's1', event_type: 'prompt', tool_name: null }),
  ]);
  assert.equal(rows.length, 3);
  assert.equal(rows[0].repeatCount, 2);
  assert.equal(rows[1].repeatCount, 1);
  assert.equal(rows[2].item.event_type, 'prompt');
});

test('mergeOlderTail deduplicates overlapping IDs', () => {
  const merged = mergeOlderTail(
    [makeRawEvent({ id: 'e1' }), makeRawEvent({ id: 'e2' })],
    [makeRawEvent({ id: 'e2' }), makeRawEvent({ id: 'e3' })],
  );
  assert.deepEqual(
    merged.map((e) => e.id),
    ['e1', 'e2', 'e3'],
  );
});

test('groupMemories formats session headers using host labels and falls back for missing sessions', () => {
  const sessions = new Map([
    [
      'sess_1',
      {
        id: 'sess_1',
        project_id: 'proj_1',
        project_name: '0x1-memory',
        source_client: 'codex',
        host: 't3-code',
        branch: 'main',
        started_at: '2026-12-01T09:00:00Z',
        ended_at: null,
        last_turn_at: '2026-12-01T10:00:00Z',
        status: 'active',
        pending_events: 0,
        memory_count: 1,
      },
    ],
  ]);
  const groups = groupMemories(
    [
      makeMemory({ id: 'm1', session_id: 'sess_1', source_client: 'codex' }),
      makeMemory({ id: 'm2', session_id: null, source_client: 'mcp' }),
    ],
    'session',
    sessions,
    {
      dayKey: (iso) => iso.slice(0, 10),
      dayLabel: (iso) => iso.slice(0, 10),
      clock: () => '09:00',
    },
  );
  assert.equal(groups.length, 2);
  assert.equal(groups[0].label, 'codex via T3 Code · 0x1-memory (main) · started 09:00');
  assert.equal(groups[1].label, 'Manual / MCP (mcp)');
});

test('computeBudgetMeter & pickDefaultTargetProject handle limits and unknown-project', () => {
  const meter = computeBudgetMeter({
    today_input_tokens: 0,
    today_output_tokens: 0,
    today_total_tokens: 950,
    today_cost_usd: 0.1,
    today_calls: 2,
    today_blocked: 0,
    total_memories: 1,
    total_projects: 1,
    pending_raw_events: 0,
    daily_token_cap: 1000,
    daily_cost_cap_usd: 1.0,
    budget_exhausted: false,
    active_provider: 'openrouter',
    active_model: 'deepseek',
    embedding_status: 'ready',
  });
  assert.equal(meter.budgetPct, 95);
  assert.equal(meter.meterClass, 'danger');
  assert.equal(meter.hasDailyLimit, true);

  const picked = pickDefaultTargetProject([
    {
      id: 'p_unknown',
      name: 'unknown-project',
      remote_url: null,
      root_paths: [],
      privacy_mode: 'full',
      created_at: '',
      updated_at: '',
    },
    {
      id: 'p_real',
      name: 'real-repo',
      remote_url: null,
      root_paths: [],
      privacy_mode: 'full',
      created_at: '',
      updated_at: '',
    },
  ]);
  assert.equal(picked, 'p_real');
});

test('effectiveBaseUrl normalizes trailing slashes and falls back to provider preset', () => {
  assert.equal(
    effectiveBaseUrl('openrouter', 'https://openrouter.ai/api/v1///'),
    'https://openrouter.ai/api/v1',
  );
  assert.equal(effectiveBaseUrl('gemini', ''), 'https://generativelanguage.googleapis.com/v1beta');
});

test('computeEnginePatch bundles connection fields on destination or key changes and validateEngineDraft checks limits', () => {
  const settings = makeSettings();
  const baseDraft = settingsToEngineDraft(settings);
  assert.equal(computeEnginePatch(settings, baseDraft, '').dirty, false);

  const changedDraft = applyProviderPreset(baseDraft, 'gemini');
  const patchRes = computeEnginePatch(settings, changedDraft, '');
  assert.equal(patchRes.dirty, true);
  assert.equal(patchRes.destinationChanged, true);
  assert.equal(patchRes.patch.provider, 'gemini');
  assert.equal(patchRes.patch.model, 'gemini-2.5-flash-lite');

  assert.equal(validateEngineDraft({ ...baseDraft, dailyTokenCap: '0' }).tokenCapInvalid, undefined);
  assert.match(
    validateEngineDraft({ ...baseDraft, dailyTokenCap: '500' }).tokenCapInvalid ?? '',
    /1,000 tokens/,
  );
  assert.match(
    validateEngineDraft({ ...baseDraft, dailyCostCap: '-1' }).error ?? '',
    /0 or higher/,
  );
});

test('effectiveEmbeddingBaseUrl & computeEnginePatch keep custom embedding endpoint and key independent from LLM', () => {
  const settings = makeSettings();
  assert.equal(
    effectiveEmbeddingBaseUrl('openrouter', settings.base_url, ''),
    'https://openrouter.ai/api/v1',
  );
  assert.equal(
    effectiveEmbeddingBaseUrl('openrouter', settings.base_url, 'https://embed.example/v1///'),
    'https://embed.example/v1',
  );

  const draft = {
    ...settingsToEngineDraft(settings),
    embeddingMode: 'api',
    embeddingModel: 'ads-embedding',
    embeddingBaseUrl: 'https://embed.example/v1',
  };
  const patchRes = computeEnginePatch(settings, draft, '', 'emb-key-test');
  assert.equal(patchRes.dirty, true);
  assert.equal(patchRes.destinationChanged, false);
  assert.equal(patchRes.embeddingDestination, 'https://embed.example/v1');
  assert.equal(patchRes.embeddingDestinationChanged, true);
  assert.equal(patchRes.patch.embedding_base_url, 'https://embed.example/v1');
  assert.equal(patchRes.patch.embedding_api_key, 'emb-key-test');
  assert.equal(patchRes.patch.api_key, undefined);
});

test('cacheHitPercent & formatCacheTokens handle inclusive and Anthropic-exclusive counts', () => {
  assert.equal(cacheHitPercent(1000, 0, 0), null);
  assert.equal(cacheHitPercent(1000, 220, 0), 22);
  assert.equal(cacheHitPercent(100, 900, 100), 82);
  assert.equal(formatCacheTokens(1000, 0, 0), '');
  assert.equal(formatCacheTokens(1000, 750, 50), '750 cached (75% hit) · 50 cache write');
  assert.equal(formatCacheTokens(1000, 0, 120), '120 cache write');
});

test('clientUsageModel formats tokens, anomaly badges, Recall Footprint, and optional reported USD', () => {
  assert.equal(formatCompactTokens(850), '850');
  assert.equal(formatCompactTokens(82019), '82.0K');
  assert.equal(formatCompactTokens(1_250_000), '1.25M');

  const sess = {
    id: 's1',
    project_id: 'p1',
    project_name: 'demo',
    source_client: 'claude-code',
    host: 'orca',
    branch: 'main',
    started_at: '2026-12-14T10:00:00Z',
    ended_at: null,
    last_turn_at: '2026-12-14T10:05:00Z',
    status: 'active',
    pending_events: 0,
    memory_count: 1,
    call1_input_tokens: 82019,
    heavy_call1: true,
    session_input_tokens: 190598,
    session_output_tokens: 635,
    session_cache_read_tokens: 87017,
    session_cache_creation_tokens: 103477,
    session_reported_cost_usd: null,
    session_turns_counted: 3,
    cache_drop_count: 2,
    model_switch_count: 1,
    last_model: 'claude-sonnet-4-6',
    recall_footprint_bytes: 1680,
    recall_footprint_tokens: 420,
    recall_skipped_count: 5,
  };

  assert.equal(sessionCacheHitPercent(sess), 46);
  const badges = sessionAnomalyBadges(sess);
  assert.deepEqual(
    badges.map((b) => ({ kind: b.kind, label: b.label })),
    [
      { kind: 'warn', label: 'Heavy Call-1' },
      { kind: 'danger', label: 'Cache Drop ×2' },
      { kind: 'warn', label: 'Model Switch' },
    ],
  );
  assert.equal(formatRecallFootprint(1680, 420, 5), '~420 tok (1.6 KB) · 5 skipped');
  assert.equal(formatRecallFootprint(0, 0, 3), '3 skipped');
  assert.equal(formatRecallFootprint(0, 0, 0), '');

  const claudeStat = {
    client: 'claude-code',
    sessions: 2,
    turns: 5,
    input_tokens: 200000,
    output_tokens: 1500,
    cache_read_tokens: 180000,
    cache_creation_tokens: 15000,
    heavy_call1_sessions: 1,
    cache_drop_count: 1,
    model_switch_count: 0,
    reported_cost_usd: null,
    recall_footprint_bytes: 1600,
    recall_footprint_tokens: 400,
    recall_skipped_count: 4,
  };
  const claudeMeta = formatClientHealthMeta(claudeStat);
  assert.match(claudeMeta, /200\.0K in/);
  assert.match(claudeMeta, /90% hit/);
  assert.doesNotMatch(claudeMeta, /\$/);

  const ocStat = { ...claudeStat, client: 'opencode', reported_cost_usd: 0.0142 };
  assert.match(formatClientHealthMeta(ocStat), /\$0\.0142/);
});
