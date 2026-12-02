import assert from 'node:assert/strict';
import test from 'node:test';
import {
  applyProviderPreset,
  computeEnginePatch,
  effectiveBaseUrl,
  effectiveEmbeddingBaseUrl,
  settingsToEngineDraft,
  validateEngineDraft,
} from '../src/controllers/engineModel.ts';
import {
  aggregateTail,
  computeBudgetMeter,
  groupMemories,
  mergeOlderTail,
  pickDefaultTargetProject,
} from '../src/controllers/streamModel.ts';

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
    distilled: false,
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
