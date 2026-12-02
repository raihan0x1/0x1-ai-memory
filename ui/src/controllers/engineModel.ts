import type { SettingsView } from '../types';

export const PROVIDER_PRESETS: Record<
  string,
  { label: string; meta: string; model: string; baseUrl: string; note: string }
> = {
  none: {
    label: 'Distillation off',
    meta: 'manual',
    model: '',
    baseUrl: '',
    note: 'Save memories manually and search with the embedding mode selected below.',
  },
  openrouter: {
    label: 'OpenRouter',
    meta: 'API',
    model: 'google/gemini-2.5-flash-lite',
    baseUrl: 'https://openrouter.ai/api/v1',
    note: 'Uses the OpenRouter adapter and sends redacted turn activity to the Base URL below.',
  },
  gemini: {
    label: 'Google Gemini API',
    meta: 'API',
    model: 'gemini-2.5-flash-lite',
    baseUrl: 'https://generativelanguage.googleapis.com/v1beta',
    note: 'Uses the Gemini adapter and sends redacted turn activity to the Base URL below.',
  },
  ollama: {
    label: 'Ollama (local LLM)',
    meta: 'local',
    model: 'qwen2.5-coder:7b',
    baseUrl: 'http://127.0.0.1:11434/v1',
    note: 'Use a loopback URL and a locally installed model for on-device distillation.',
  },
  openai_compatible: {
    label: 'OpenAI-compatible endpoint',
    meta: 'API',
    model: 'gpt-4.1-nano',
    baseUrl: 'https://api.openai.com/v1',
    note: 'Redacted turn activity goes to the configured endpoint for distillation.',
  },
  cli_claude: {
    label: 'Claude CLI (claude -p)',
    meta: 'opt-in',
    model: 'haiku',
    baseUrl: '',
    note: 'OPT-IN WARNING: Uses your Claude rolling quota and carries Anthropic consumer OAuth ToS caveats. Protected by OX1_MEMORY_INTERNAL=1 and disabled hooks.',
  },
  cli_codex: {
    label: 'Codex CLI (codex exec)',
    meta: 'opt-in',
    model: '',
    baseUrl: '',
    note: 'OPT-IN WARNING: Uses your Codex or ChatGPT rolling quota. Runs ephemeral read-only with features.hooks=false.',
  },
  cli_agy: {
    label: 'Antigravity CLI (agy -p)',
    meta: 'opt-in',
    model: '',
    baseUrl: '',
    note: 'OPT-IN WARNING: Uses Antigravity quota. Guarded by OX1_MEMORY_INTERNAL=1 recursion prevention.',
  },
};

export const PROVIDER_OPTIONS = Object.entries(PROVIDER_PRESETS).map(([value, p]) => ({
  value,
  label: p.label,
  meta: p.meta,
}));

export const EMBEDDING_OPTIONS = [
  { value: 'local_onnx', label: 'Local ONNX', meta: '384d' },
  { value: 'fts_only', label: 'Keyword search only', meta: 'FTS5' },
  { value: 'api', label: 'API embeddings', meta: 'API' },
];

export const EMBEDDING_HINTS: Record<string, string> = {
  local_onnx: 'Keyword and meaning-based search. The model downloads once and runs on this device.',
  fts_only: 'Matches keywords without downloading or running an embedding model.',
  api: 'Sends global search queries and eligible memory content to the API below. Changing models requires re-embedding existing memory vectors for accurate results.',
};

export interface EngineDraft {
  provider: string;
  model: string;
  baseUrl: string;
  dailyTokenCap: string;
  dailyCostCap: string;
  sessionBudget: string;
  embeddingMode: string;
  embeddingModel: string;
  embeddingBaseUrl: string;
  retentionDays: string;
  idleSeconds: string;
}

function trimTrailingSlashes(raw: string): string {
  const trimmed = raw.trim();
  let end = trimmed.length;
  while (trimmed.endsWith('/', end)) {
    end -= 1;
  }
  return trimmed.slice(0, end);
}

export function effectiveBaseUrl(provider: string, baseUrl: string): string {
  return (
    trimTrailingSlashes(baseUrl) ||
    PROVIDER_PRESETS[provider]?.baseUrl ||
    'https://api.openai.com/v1'
  );
}

export function effectiveEmbeddingBaseUrl(
  provider: string,
  baseUrl: string,
  embeddingBaseUrl: string,
): string {
  return trimTrailingSlashes(embeddingBaseUrl) || effectiveBaseUrl(provider, baseUrl);
}

export function settingsToEngineDraft(settings: SettingsView): EngineDraft {
  return {
    provider: settings.provider,
    model: settings.model,
    baseUrl: settings.base_url,
    dailyTokenCap: String(settings.daily_token_cap),
    dailyCostCap: String(settings.daily_cost_cap_usd),
    sessionBudget: String(settings.session_start_token_budget),
    embeddingMode: settings.embedding_mode,
    embeddingModel: settings.embedding_model,
    embeddingBaseUrl: settings.embedding_base_url ?? '',
    retentionDays: String(settings.raw_event_retention_days),
    idleSeconds: String(settings.distill_idle_seconds),
  };
}

export function applyProviderPreset(draft: EngineDraft, nextProvider: string): EngineDraft {
  const preset = PROVIDER_PRESETS[nextProvider];
  return {
    ...draft,
    provider: nextProvider,
    model: preset ? preset.model : draft.model,
    baseUrl: preset ? preset.baseUrl : draft.baseUrl,
  };
}

export function computeEnginePatch(
  settings: SettingsView | null,
  draft: EngineDraft,
  apiKeyInput: string,
  embeddingApiKeyInput = '',
) {
  const connection = { provider: draft.provider, model: draft.model, base_url: draft.baseUrl };
  const numericDraft = {
    ...connection,
    daily_token_cap: Number(draft.dailyTokenCap),
    daily_cost_cap_usd: Number(draft.dailyCostCap),
    session_start_token_budget: Number(draft.sessionBudget),
    embedding_mode: draft.embeddingMode,
    embedding_model: draft.embeddingModel,
    embedding_base_url: draft.embeddingBaseUrl,
    raw_event_retention_days: Number(draft.retentionDays),
    distill_idle_seconds: Number(draft.idleSeconds),
  };
  const patch: Record<string, string | number | boolean> = Object.fromEntries(
    Object.entries(numericDraft).filter(
      ([key, value]) => settings?.[key as keyof SettingsView] !== value,
    ),
  );
  const destination = effectiveBaseUrl(draft.provider, draft.baseUrl);
  const destinationChanged =
    draft.provider !== settings?.provider ||
    destination !== effectiveBaseUrl(draft.provider, settings?.base_url ?? '');
  const hasNewKey = apiKeyInput.trim() !== '';
  if (destinationChanged || patch.model !== undefined || hasNewKey) {
    Object.assign(patch, connection);
  }
  if (hasNewKey) patch.api_key = apiKeyInput.trim();

  const embeddingDestination = effectiveEmbeddingBaseUrl(
    draft.provider,
    draft.baseUrl,
    draft.embeddingBaseUrl,
  );
  const savedEmbeddingDestination = settings
    ? effectiveEmbeddingBaseUrl(settings.provider, settings.base_url, settings.embedding_base_url)
    : '';
  const embeddingDestinationChanged =
    Boolean(settings) && embeddingDestination !== savedEmbeddingDestination;
  const hasNewEmbeddingKey = embeddingApiKeyInput.trim() !== '';
  if (hasNewEmbeddingKey) {
    patch.embedding_base_url = draft.embeddingBaseUrl;
    patch.embedding_api_key = embeddingApiKeyInput.trim();
  }

  const dirty = Boolean(settings) && Object.keys(patch).length > 0;
  return {
    connection,
    patch,
    destination,
    destinationChanged,
    embeddingDestination,
    embeddingDestinationChanged,
    hasNewKey,
    hasNewEmbeddingKey,
    dirty,
  };
}

export interface EngineValidationResult {
  error?: string;
  tokenCapInvalid?: string;
}

export function validateEngineDraft(draft: EngineDraft): EngineValidationResult {
  const dailyTokenCap = Number(draft.dailyTokenCap);
  const dailyCostCap = Number(draft.dailyCostCap);
  if (!Number.isFinite(dailyTokenCap) || dailyTokenCap < 0) {
    return { error: 'Daily token limit must be 0 or higher.' };
  }
  if (!Number.isFinite(dailyCostCap) || dailyCostCap < 0) {
    return { error: 'Daily cost limit must be 0 or higher.' };
  }
  if (dailyTokenCap > 0 && dailyTokenCap < 1000) {
    return { tokenCapInvalid: 'Enter 0 for unlimited or at least 1,000 tokens.' };
  }
  return {};
}
