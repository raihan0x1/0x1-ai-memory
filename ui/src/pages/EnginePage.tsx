import { Suspense, lazy, useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from 'react';
import {
  api,
  formatLocalTime,
  formatPlatformName,
  formatUsd,
  formatUtcTime,
} from '../api';
import { ModalDialog } from '../components/ModalDialog';
import { formatCacheTokens } from '../controllers/clientUsageModel';

const BackupSyncPanel = lazy(() =>
  import('../components/BackupSyncPanel').then((m) => ({ default: m.BackupSyncPanel })),
);
import { PaginationBar } from '../components/PaginationBar';
import { RimSelect } from '../components/RimSelect';
import {
  applyProviderPreset,
  computeEnginePatch,
  EMBEDDING_HINTS,
  EMBEDDING_OPTIONS,
  PROVIDER_OPTIONS,
  PROVIDER_PRESETS,
  settingsToEngineDraft,
  validateEngineDraft,
  type EngineDraft,
} from '../controllers/engineModel';
import type {
  ConnectionTestResult,
  DaemonInfo,
  Project,
  ProviderBalanceView,
  SettingsView,
  UpdateStatusResponse,
  UsageEntry,
  UsageSummary,
} from '../types';

interface EnginePageProps {
  active: boolean;
  sseUsageTick: number;
  projects: Project[];
  summary: UsageSummary | null;
  daemon: DaemonInfo | null;
  daemonLoading?: boolean;
  updateStatus: UpdateStatusResponse | null;
  onCheckUpdates: () => Promise<void>;
  onOpenUpdateModal: () => void;
  onOpenWhatsNew: () => void;
  onSaved: () => Promise<void>;
  onDaemonStopped: () => void;
}

export function EnginePage({
  active,
  sseUsageTick,
  projects,
  summary,
  daemon,
  daemonLoading = false,
  updateStatus,
  onCheckUpdates,
  onOpenUpdateModal,
  onOpenWhatsNew,
  onSaved,
  onDaemonStopped,
}: EnginePageProps) {
  const [settings, setSettings] = useState<SettingsView | null>(null);
  const [usage, setUsage] = useState<UsageEntry[]>([]);
  const [usageTotal, setUsageTotal] = useState(0);
  const [usagePage, setUsagePage] = useState(1);
  const [usagePageSize, setUsagePageSize] = useState(20);
  const [usageSort, setUsageSort] = useState<{
    col: 'time' | 'provider' | 'model' | 'operation' | 'tokens' | 'cost';
    dir: 'ascending' | 'descending';
  }>({ col: 'time', dir: 'descending' });
  const [usageSortAnnouncement, setUsageSortAnnouncement] = useState('');
  const [usageLoading, setUsageLoading] = useState(true);
  const [usageError, setUsageError] = useState<string | null>(null);
  const usageVersion = useRef(0);
  const [balance, setBalance] = useState<ProviderBalanceView | null>(null);
  const [balanceLoading, setBalanceLoading] = useState(false);
  const [balanceRefreshing, setBalanceRefreshing] = useState(false);
  const [balanceError, setBalanceError] = useState<string | null>(null);
  const balanceVersion = useRef(0);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const [provider, setProvider] = useState('none');
  const [model, setModel] = useState('');
  const [baseUrl, setBaseUrl] = useState('');
  const [apiKeyInput, setApiKeyInput] = useState('');
  const [showKey, setShowKey] = useState(false);
  const [dailyTokenCap, setDailyTokenCap] = useState('250000');
  const [dailyCostCap, setDailyCostCap] = useState('0.5');
  const [sessionBudget, setSessionBudget] = useState('450');
  const [embeddingMode, setEmbeddingMode] = useState('local_onnx');
  const [embeddingModel, setEmbeddingModel] = useState('all-MiniLM-L6-v2');
  const [embeddingBaseUrl, setEmbeddingBaseUrl] = useState('');
  const [embeddingApiKeyInput, setEmbeddingApiKeyInput] = useState('');
  const [showEmbeddingKey, setShowEmbeddingKey] = useState(false);
  const [retentionDays, setRetentionDays] = useState('14');
  const [idleSeconds, setIdleSeconds] = useState('120');

  const [saving, setSaving] = useState(false);
  const [testing, setTesting] = useState(false);
  const [saveNotice, setSaveNotice] = useState<string | null>(null);
  const [testResult, setTestResult] = useState<ConnectionTestResult | null>(null);
  const testVersion = useRef(0);
  const [autostartBusy, setAutostartBusy] = useState(false);
  const [checkingUpdates, setCheckingUpdates] = useState(false);
  const [autoCheckBusy, setAutoCheckBusy] = useState(false);
  const [daemonNotice, setDaemonNotice] = useState<{ kind: 'ok' | 'danger'; text: string } | null>(
    null,
  );
  const [confirmStopOpen, setConfirmStopOpen] = useState(false);
  const [stopping, setStopping] = useState(false);

  const syncFormFromSettings = useCallback((s: SettingsView) => {
    const next = settingsToEngineDraft(s);
    setProvider(next.provider);
    setModel(next.model);
    setBaseUrl(next.baseUrl);
    setDailyTokenCap(next.dailyTokenCap);
    setDailyCostCap(next.dailyCostCap);
    setSessionBudget(next.sessionBudget);
    setEmbeddingMode(next.embeddingMode);
    setEmbeddingModel(next.embeddingModel);
    setEmbeddingBaseUrl(next.embeddingBaseUrl);
    setRetentionDays(next.retentionDays);
    setIdleSeconds(next.idleSeconds);
  }, []);

  const loadSettings = useCallback(async () => {
    setLoading(true);
    setLoadError(null);
    try {
      const s = await api.settings();
      setSettings(s);
      syncFormFromSettings(s);
    } catch (e) {
      setLoadError(e instanceof Error ? e.message : 'Failed to load settings');
    } finally {
      setLoading(false);
    }
  }, [syncFormFromSettings]);

  const prevUsageTickRef = useRef(sseUsageTick);
  const latestUsageTickRef = useRef(sseUsageTick);
  latestUsageTickRef.current = sseUsageTick;

  const loadUsage = useCallback(async () => {
    const version = ++usageVersion.current;
    prevUsageTickRef.current = latestUsageTickRef.current;
    setUsageLoading(true);
    setUsageError(null);
    try {
      const u = await api.usageHistory({
        limit: usagePageSize,
        offset: (usagePage - 1) * usagePageSize,
      });
      if (version !== usageVersion.current) return;
      if (u.total > 0 && (usagePage - 1) * usagePageSize >= u.total) {
        setUsagePage(Math.max(1, Math.ceil(u.total / usagePageSize)));
        return;
      }
      setUsage(u.usage);
      setUsageTotal(u.total);
    } catch (e) {
      if (version === usageVersion.current) {
        setUsageError(e instanceof Error ? e.message : 'Failed to load usage ledger');
      }
    } finally {
      if (version === usageVersion.current) setUsageLoading(false);
    }
  }, [usagePage, usagePageSize]);

  useEffect(() => {
    void loadSettings();
  }, [loadSettings]);

  const loadBalance = useCallback(async (refresh = false) => {
    const version = ++balanceVersion.current;
    if (refresh) setBalanceRefreshing(true);
    else setBalanceLoading(true);
    setBalanceError(null);
    try {
      const b = await api.providerBalance(refresh);
      if (version === balanceVersion.current) setBalance(b);
    } catch (e) {
      if (version === balanceVersion.current) {
        setBalanceError(e instanceof Error ? e.message : 'Failed to load provider balance');
      }
    } finally {
      if (version === balanceVersion.current) {
        setBalanceLoading(false);
        setBalanceRefreshing(false);
      }
    }
  }, []);

  useEffect(() => {
    if (active) {
      void loadUsage();
      void loadBalance(false);
    }
  }, [active, loadUsage, loadBalance]);

  useEffect(() => {
    if (!active || sseUsageTick === prevUsageTickRef.current) return;
    prevUsageTickRef.current = sseUsageTick;
    const t = window.setTimeout(() => void loadUsage(), 300);
    return () => window.clearTimeout(t);
  }, [active, sseUsageTick, loadUsage]);

  function clearConnectionResult() {
    testVersion.current += 1;
    setTestResult(null);
    setError(null);
  }

  const engineDraft: EngineDraft = {
    provider,
    model,
    baseUrl,
    dailyTokenCap,
    dailyCostCap,
    sessionBudget,
    embeddingMode,
    embeddingModel,
    embeddingBaseUrl,
    retentionDays,
    idleSeconds,
  };

  function onProviderChange(next: string) {
    if (next === provider) return;
    const updated = applyProviderPreset(engineDraft, next);
    setProvider(updated.provider);
    setModel(updated.model);
    setBaseUrl(updated.baseUrl);
    setApiKeyInput('');
    clearConnectionResult();
  }

  const {
    connection,
    patch,
    destinationChanged,
    embeddingDestination,
    embeddingDestinationChanged,
    hasNewKey,
    dirty,
  } = computeEnginePatch(settings, engineDraft, apiKeyInput, embeddingApiKeyInput);

  async function handleSave(e: FormEvent<HTMLFormElement>) {
    e.preventDefault();
    if (!dirty || saving || testing || autoCheckBusy) return;
    const validation = validateEngineDraft(engineDraft);
    if (validation.error) {
      setError(validation.error);
      return;
    }
    if (validation.tokenCapInvalid) {
      const input = e.currentTarget.elements.namedItem('daily_token_cap');
      if (input instanceof HTMLInputElement) {
        input.setCustomValidity(validation.tokenCapInvalid);
        input.reportValidity();
      }
      return;
    }
    setSaving(true);
    setError(null);
    setSaveNotice(null);
    try {
      const updated = await api.patchSettings(patch);
      setSettings(updated);
      syncFormFromSettings(updated);
      setApiKeyInput('');
      setEmbeddingApiKeyInput('');
      setTestResult(null);
      setSaveNotice('Settings saved for new work.');
      await Promise.all([onSaved(), loadBalance(true)]);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to save settings');
    } finally {
      setSaving(false);
    }
  }

  function discardDraft(form: HTMLFormElement | null) {
    if (!settings) return;
    const tokenInput = form?.elements.namedItem('daily_token_cap');
    if (tokenInput instanceof HTMLInputElement) tokenInput.setCustomValidity('');
    syncFormFromSettings(settings);
    setApiKeyInput('');
    setEmbeddingApiKeyInput('');
    setSaveNotice(null);
    clearConnectionResult();
  }

  async function handleTest() {
    if (!settings || testing || saving || provider === 'none') return;
    const version = ++testVersion.current;
    setTesting(true);
    setError(null);
    setTestResult(null);
    try {
      const res = await api.testEngine({
        ...connection,
        ...(hasNewKey ? { api_key: apiKeyInput.trim() } : {}),
      });
      if (version === testVersion.current) setTestResult(res);
      await Promise.all([loadUsage(), onSaved()]);
    } catch (err) {
      if (version === testVersion.current) {
        setError(err instanceof Error ? err.message : 'Failed to test distillation');
      }
    } finally {
      setTesting(false);
    }
  }

  async function handleAutostartToggle(enabled: boolean) {
    setAutostartBusy(true);
    setDaemonNotice(null);
    try {
      const updated = await api.setAutostart(enabled);
      setDaemonNotice({
        kind: 'ok',
        text: updated.enabled
          ? 'Auto-Start enabled for future logins.'
          : 'Auto-Start disabled. The running Daemon stays active.',
      });
      await onSaved();
    } catch (e) {
      setDaemonNotice({
        kind: 'danger',
        text: e instanceof Error ? e.message : 'Failed to update Auto-Start',
      });
    } finally {
      setAutostartBusy(false);
    }
  }

  async function handleCheckUpdates() {
    setCheckingUpdates(true);
    setDaemonNotice(null);
    try {
      await onCheckUpdates();
    } catch (e) {
      setDaemonNotice({
        kind: 'danger',
        text: e instanceof Error ? e.message : 'Failed to check for updates',
      });
    } finally {
      setCheckingUpdates(false);
    }
  }

  async function handleAutoUpdateToggle(enabled: boolean) {
    setAutoCheckBusy(true);
    setDaemonNotice(null);
    try {
      const updated = await api.patchSettings({ auto_update_check: enabled });
      setSettings(updated);
      setDaemonNotice({
        kind: 'ok',
        text: updated.auto_update_check
          ? 'Automatic 30-minute update checks enabled.'
          : 'Automatic update checks disabled (manual checks still work).',
      });
      await onSaved();
    } catch (e) {
      setDaemonNotice({
        kind: 'danger',
        text: e instanceof Error ? e.message : 'Failed to update check preference',
      });
    } finally {
      setAutoCheckBusy(false);
    }
  }

  async function handleConfirmStop() {
    setStopping(true);
    setDaemonNotice(null);
    try {
      await api.stopDaemon();
      setConfirmStopOpen(false);
      onDaemonStopped();
    } catch (e) {
      setDaemonNotice({
        kind: 'danger',
        text: e instanceof Error ? e.message : 'Failed to stop Daemon',
      });
    } finally {
      setStopping(false);
    }
  }

  const preset = PROVIDER_PRESETS[provider];
  const activePreset = summary ? PROVIDER_PRESETS[summary.active_provider] : undefined;
  const connectionBusy = !settings || saving;
  const keyHint = destinationChanged
    ? 'Enter credentials for the new destination if it requires authentication.'
    : settings?.has_api_key
      ? `Blank keeps the current key (${settings.api_key_masked || 'from environment'}).`
      : 'Enter an API key or an env:VAR reference if the endpoint requires authentication.';

  const sortedUsage = useMemo(() => {
    const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });
    const factor = usageSort.dir === 'ascending' ? 1 : -1;
    return [...usage].sort((a, b) => {
      switch (usageSort.col) {
        case 'time':
          return factor * (Date.parse(a.created_at) - Date.parse(b.created_at));
        case 'provider':
          return factor * collator.compare(a.provider, b.provider);
        case 'model':
          return factor * collator.compare(a.model || 'none', b.model || 'none');
        case 'operation':
          return factor * collator.compare(a.operation, b.operation);
        case 'tokens':
          return factor * (a.input_tokens + a.output_tokens - (b.input_tokens + b.output_tokens));
        case 'cost':
          return (
            factor *
            ((a.cost_known === false ? -1 : a.estimated_cost_usd) -
              (b.cost_known === false ? -1 : b.estimated_cost_usd))
          );
        default:
          return 0;
      }
    });
  }, [usage, usageSort]);

  function toggleUsageSort(
    col: 'time' | 'provider' | 'model' | 'operation' | 'tokens' | 'cost',
    label: string,
  ) {
    setUsageSort((prev) => {
      const nextDir =
        prev.col === col && prev.dir === 'ascending' ? 'descending' : 'ascending';
      setUsageSortAnnouncement(`Sorted by ${label}, ${nextDir}, ${usage.length} rows`);
      return { col, dir: nextDir };
    });
  }

  return (
    <div className="stack">
      <div className="page-head" style={{ marginBottom: 0 }}>
        <h1 className="page-title">Engine &amp; budget</h1>
      </div>

      <nav className="engine-jump" aria-label="Engine sections">
        <a className="jump-link" href="#sec-engine-usage">
          Usage summary
        </a>
        <a className="jump-link" href="#sec-engine-settings">
          Engine settings
        </a>
        <a className="jump-link" href="#sec-engine-ledger">
          Usage ledger
        </a>
        <a className="jump-link" href="#sec-engine-backups">
          Backups &amp; sync
        </a>
        <a className="jump-link" href="#sec-engine-daemon">
          Daemon &amp; Auto-Start
        </a>
      </nav>

      <section id="sec-engine-usage" className="panel" aria-labelledby="engine-usage">
        <div className="panel-header">
          <div>
            <h2 className="panel-title" id="engine-usage">Usage &amp; billing summary</h2>
            <p className="field-hint">
              Today resets at 00:00 UTC. Local all-time totals keep full history even after raw events prune.
            </p>
          </div>
          {summary?.budget_exhausted ? <span className="tag warn">Daily limit reached</span> : null}
        </div>
        {summary ? (
          <>
            <dl className="engine-usage-grid">
              <div className="metric-cell">
                <dt className="metric-label">Active distillation</dt>
                <dd>
                  {activePreset?.label ?? summary.active_provider}
                  {summary.active_provider !== 'none' && summary.active_model ? (
                    <div className="metric-sub measure engine-model">{summary.active_model}</div>
                  ) : null}
                </dd>
              </div>
              <div className="metric-cell">
                <dt className="metric-label">Today (UTC)</dt>
                <dd className="stack-sm" style={{ gap: 6 }}>
                  <span className="measure">{formatUsd(summary.today_cost_usd)}</span>
                  <div className="kv-grid">
                    <span className="kv-pair">
                      <span className="kv-k">Tokens</span>
                      <span className="kv-v">{summary.today_total_tokens.toLocaleString()}</span>
                    </span>
                    <span className="kv-pair">
                      <span className="kv-k">Caps</span>
                      <span className="kv-v">
                        {summary.daily_token_cap > 0
                          ? summary.daily_token_cap.toLocaleString()
                          : 'Unlimited'}{' '}
                        /{' '}
                        {summary.daily_cost_cap_usd > 0
                          ? formatUsd(summary.daily_cost_cap_usd)
                          : 'Unlimited'}
                      </span>
                    </span>
                    <span className="kv-pair">
                      <span className="kv-k">Calls</span>
                      <span className="kv-v">{summary.today_calls.toLocaleString()}</span>
                    </span>
                    {(() => {
                      const cacheLabel = formatCacheTokens(
                        summary.today_input_tokens,
                        summary.today_cache_read_tokens,
                        summary.today_cache_creation_tokens,
                      );
                      return cacheLabel ? (
                        <span className="kv-pair">
                          <span className="kv-k">Cache</span>
                          <span className="kv-v kv-v--ok">{cacheLabel}</span>
                        </span>
                      ) : null;
                    })()}
                    {(summary.today_unpriced_calls ?? 0) > 0 ? (
                      <span className="kv-pair">
                        <span className="kv-k">Unpriced</span>
                        <span className="kv-v">{summary.today_unpriced_calls}</span>
                      </span>
                    ) : null}
                  </div>
                </dd>
              </div>
              <div className="metric-cell">
                <dt className="metric-label">All-Time &amp; 30-day ledger</dt>
                <dd className="stack-sm" style={{ gap: 6 }}>
                  <span className="measure">{formatUsd(summary.all_time_cost_usd)}</span>
                  <div className="kv-grid">
                    <span className="kv-pair">
                      <span className="kv-k">Tokens</span>
                      <span className="kv-v">
                        {(summary.all_time_total_tokens ?? 0).toLocaleString()}
                      </span>
                    </span>
                    <span className="kv-pair">
                      <span className="kv-k">Calls</span>
                      <span className="kv-v">{(summary.all_time_calls ?? 0).toLocaleString()}</span>
                    </span>
                    <span className="kv-pair">
                      <span className="kv-k">30d</span>
                      <span className="kv-v">
                        {formatUsd(summary.last_30d_cost_usd)} (
                        {(summary.last_30d_total_tokens ?? 0).toLocaleString()} tok)
                      </span>
                    </span>
                    {(() => {
                      const cacheLabel = formatCacheTokens(
                        summary.all_time_input_tokens,
                        summary.all_time_cache_read_tokens,
                        summary.all_time_cache_creation_tokens,
                      );
                      return cacheLabel ? (
                        <span className="kv-pair">
                          <span className="kv-k">Cache</span>
                          <span className="kv-v kv-v--ok">{cacheLabel}</span>
                        </span>
                      ) : null;
                    })()}
                    {summary.first_usage_at ? (
                      <span className="kv-pair">
                        <span className="kv-k">Since</span>
                        <span className="kv-v">{formatLocalTime(summary.first_usage_at)}</span>
                      </span>
                    ) : null}
                  </div>
                </dd>
              </div>
            </dl>

            <div className="engine-balance-band">
              <div className="engine-balance-head">
                <div>
                  <h3 className="engine-balance-title">Provider billing &amp; key balance</h3>
                  <p className="field-hint">
                    {balance?.source === 'openrouter_key'
                      ? 'Live OpenRouter API key usage and credit limit'
                      : balance?.source === 'deepseek_balance'
                        ? 'Live DeepSeek account balance'
                        : 'Queried directly from provider balance API when supported'}
                  </p>
                </div>
                <button
                  type="button"
                  className="btn-subtle"
                  disabled={balanceLoading || balanceRefreshing}
                  aria-busy={balanceLoading || balanceRefreshing}
                  onClick={() => void loadBalance(true)}
                >
                  {balanceRefreshing ? 'Refreshing…' : 'Refresh balance'}
                </button>
              </div>

              {balanceError ? (
                <div className="callout danger" role="alert" style={{ margin: 'var(--space-sm)' }}>
                  <span>{balanceError}</span>
                </div>
              ) : balanceLoading && !balance ? (
                <div className="panel-body field-hint" role="status">
                  Checking provider balance…
                </div>
              ) : balance?.source === 'openrouter_key' && balance.key_usage_total_usd !== null ? (
                <dl className="engine-balance-grid">
                  <div className="metric-cell">
                    <dt className="metric-label">OpenRouter key spend (total)</dt>
                    <dd>
                      <span className="measure">{formatUsd(balance.key_usage_total_usd)}</span>
                      <div className="metric-sub measure">
                        Monthly {formatUsd(balance.key_usage_monthly_usd)} · Daily{' '}
                        {formatUsd(balance.key_usage_daily_usd)}
                      </div>
                    </dd>
                  </div>
                  <div className="metric-cell">
                    <dt className="metric-label">Remaining key limit</dt>
                    <dd>
                      <span className="measure">
                        {balance.limit_remaining_usd !== null
                          ? formatUsd(balance.limit_remaining_usd)
                          : 'No key limit set'}
                      </span>
                      <div className="metric-sub measure">
                        {balance.limit_usd !== null
                          ? `Cap ${formatUsd(balance.limit_usd)}${balance.limit_reset ? ` (${balance.limit_reset})` : ''}`
                          : 'Controlled in OpenRouter key settings'}
                      </div>
                    </dd>
                  </div>
                  <div className="metric-cell">
                    <dt className="metric-label">0x1-memory local share</dt>
                    <dd>
                      <span className="measure">{formatUsd(summary.all_time_cost_usd)}</span>
                      <div className="metric-sub measure">
                        vs {formatUsd(balance.key_usage_total_usd)} total key spend
                      </div>
                    </dd>
                  </div>
                </dl>
              ) : balance?.source === 'deepseek_balance' && balance.account_balance !== null ? (
                <dl className="engine-balance-grid">
                  <div className="metric-cell">
                    <dt className="metric-label">DeepSeek total balance</dt>
                    <dd>
                      <span className="measure">
                        {formatUsd(balance.account_balance, undefined, balance.currency)}
                      </span>
                      <div className="metric-sub">
                        Status: {balance.is_available ? 'available' : 'unavailable'}
                      </div>
                    </dd>
                  </div>
                  <div className="metric-cell">
                    <dt className="metric-label">Topped-up / Granted</dt>
                    <dd>
                      <span className="measure">
                        {formatUsd(balance.topped_up_balance, undefined, balance.currency)}
                      </span>
                      <div className="metric-sub measure">
                        Granted: {formatUsd(balance.granted_balance, undefined, balance.currency)}
                      </div>
                    </dd>
                  </div>
                  <div className="metric-cell">
                    <dt className="metric-label">0x1-memory local ledger</dt>
                    <dd>
                      <span className="measure">{formatUsd(summary.all_time_cost_usd)}</span>
                      <div className="metric-sub measure">
                        {(summary.all_time_calls ?? 0).toLocaleString()} calls recorded
                      </div>
                    </dd>
                  </div>
                </dl>
              ) : null}

              {balance?.note ? (
                <p className="engine-usage-note field-hint">
                  {balance.note} Checked {formatLocalTime(balance.fetched_at)}.
                </p>
              ) : balance ? (
                <p className="engine-usage-note field-hint">
                  Checked {formatLocalTime(balance.fetched_at)}.
                </p>
              ) : null}
            </div>
          </>
        ) : (
          <div className="panel-body field-hint" role="status">
            {daemonLoading ? 'Loading usage…' : 'Usage is currently unavailable.'}
          </div>
        )}
        {summary && summary.today_blocked > 0 ? (
          <p className="engine-usage-note field-hint">
            Blocked requests today: {summary.today_blocked.toLocaleString()}. Skipped distillation
            batches stay in raw activity until they expire and are excluded from recovery.
          </p>
        ) : null}
      </section>

      <form id="sec-engine-settings" className="panel" aria-labelledby="engine-settings" method="post" onSubmit={handleSave}>
        <div className="panel-header">
          <div>
            <h2 className="panel-title" id="engine-settings">Engine settings</h2>
            {dirty ? <p className="field-hint">Unsaved changes</p> : null}
          </div>
          <div className="head-actions">
            {dirty ? (
              <button
                type="button"
                className="btn"
                disabled={saving}
                onClick={(e) => discardDraft(e.currentTarget.form)}
              >
                Discard changes
              </button>
            ) : null}
            <button
              type="submit"
              className="btn btn-primary"
              disabled={!dirty || saving || testing || autoCheckBusy}
              aria-busy={saving}
            >
              {saving ? 'Saving…' : 'Save settings'}
            </button>
          </div>
        </div>

        <div className="panel-body stack">
          {loading ? <div className="field-hint" role="status">Loading settings…</div> : null}
          {loadError ? (
            <div className="callout danger" role="alert">
              <span>Could not load settings. {loadError}</span>
              <button type="button" className="btn" onClick={() => void loadSettings()}>
                Retry loading
              </button>
            </div>
          ) : null}
          {error ? <div className="callout danger" role="alert">{error}</div> : null}
          {saveNotice && !dirty ? <div className="callout ok" role="status">{saveNotice}</div> : null}
          {testResult ? (
            <div
              className={`callout ${testResult.status === 'budget_blocked' ? 'warn' : testResult.ok ? 'ok' : 'danger'}`}
              role="status"
            >
              <span>{testResult.message}</span>
              <span className="measure">
                {testResult.latency_ms} ms
                {testResult.cost_known === false
                  ? ' · pricing unknown'
                  : testResult.estimated_cost_usd > 0
                    ? ` · $${testResult.estimated_cost_usd.toPrecision(3)}`
                    : ''}
              </span>
            </div>
          ) : null}

          {settings ? (
            <>
              <fieldset className="engine-fieldset stack-sm" disabled={saving}>
                <legend>Distillation</legend>
                <div className="grid-2">
                  <div className="field">
                    <label htmlFor="eng-provider">Memory LLM provider</label>
                    <RimSelect
                      id="eng-provider"
                      ariaLabel="Memory LLM provider"
                      fullWidth
                      disabled={saving}
                      value={provider}
                      options={PROVIDER_OPTIONS}
                      onChange={onProviderChange}
                    />
                  </div>
                  {provider !== 'none' ? (
                    <div className="field">
                      <label htmlFor="eng-model">Model</label>
                      <input
                        id="eng-model"
                        name="model"
                        className="input input--mono"
                        placeholder={preset?.model || undefined}
                        spellCheck={false}
                        autoCapitalize="none"
                        value={model}
                        onChange={(e) => {
                          setModel(e.target.value);
                          clearConnectionResult();
                        }}
                      />
                    </div>
                  ) : null}
                </div>
                {preset ? <p className="field-hint">{preset.note}</p> : null}
                {provider !== 'none' && !provider.startsWith('cli_') ? (
                  <div className="grid-2">
                    <div className="field">
                      <label htmlFor="eng-url">Base URL</label>
                      <input
                        id="eng-url"
                        name="base_url"
                        type="url"
                        className="input input--mono"
                        placeholder={preset?.baseUrl}
                        spellCheck={false}
                        autoCapitalize="none"
                        value={baseUrl}
                        onChange={(e) => {
                          setBaseUrl(e.target.value);
                          clearConnectionResult();
                        }}
                      />
                    </div>
                    <div className="field">
                      <label htmlFor="eng-key">API key</label>
                      <div className="password-row">
                        <input
                          id="eng-key"
                          name="api_key"
                          type={showKey ? 'text' : 'password'}
                          className="input input--mono"
                          autoComplete="off"
                          aria-describedby="eng-key-hint"
                          value={apiKeyInput}
                          onChange={(e) => {
                            setApiKeyInput(e.target.value);
                            clearConnectionResult();
                          }}
                        />
                        <button
                          type="button"
                          className="btn"
                          aria-pressed={showKey}
                          aria-controls="eng-key"
                          onClick={() => setShowKey((prev) => !prev)}
                        >
                          {showKey ? 'Hide' : 'Show'}
                        </button>
                      </div>
                      <span className="field-hint" id="eng-key-hint">{keyHint}</span>
                    </div>
                  </div>
                ) : null}
                {provider !== 'none' ? (
                  <div className="head-actions" style={{ alignItems: 'center' }}>
                    <button
                      type="button"
                      className="btn"
                      disabled={testing || connectionBusy}
                      aria-busy={testing}
                      aria-describedby="eng-test-hint"
                      onClick={() => void handleTest()}
                    >
                      {testing ? 'Testing…' : 'Test distillation'}
                    </button>
                    <p id="eng-test-hint" className="field-hint">
                      Uses the draft provider, saved daily limits, and a small sample that can use
                      provider credits.
                    </p>
                  </div>
                ) : null}
              </fieldset>

              <fieldset className="engine-fieldset stack-sm" disabled={saving}>
                <legend>Daily budget</legend>
                <div className="grid-2">
                  <div className="field">
                    <label htmlFor="eng-tok">Token limit</label>
                    <input
                      id="eng-tok"
                      name="daily_token_cap"
                      type="number"
                      min={0}
                      step={1}
                      required
                      aria-describedby="eng-tok-hint"
                      className="input input--mono"
                      value={dailyTokenCap}
                      onChange={(e) => {
                        e.currentTarget.setCustomValidity('');
                        setDailyTokenCap(e.target.value);
                      }}
                    />
                    <span className="field-hint" id="eng-tok-hint">0 = Unlimited. Otherwise enter 1,000 or more.</span>
                  </div>
                  <div className="field">
                    <label htmlFor="eng-cost">Cost limit (USD)</label>
                    <input
                      id="eng-cost"
                      name="daily_cost_cap_usd"
                      type="number"
                      min={0}
                      step="any"
                      required
                      aria-describedby="eng-cost-hint"
                      className="input input--mono"
                      value={dailyCostCap}
                      onChange={(e) => setDailyCostCap(e.target.value)}
                    />
                    <span className="field-hint" id="eng-cost-hint">0 = Unlimited. Provider limits still apply.</span>
                  </div>
                </div>
                {(dailyTokenCap.trim() !== '' && Number(dailyTokenCap) === 0) ||
                (dailyCostCap.trim() !== '' && Number(dailyCostCap) === 0) ? (
                  <div className="callout warn" role="status">
                    <span>
                      A limit of 0 removes the daemon-side cap. Provider billing and rate limits
                      still apply.
                    </span>
                  </div>
                ) : null}
                <p className="field-hint">
                  A reached limit blocks new calls. A call already in progress can exceed the limit.
                </p>
              </fieldset>

              <fieldset className="engine-fieldset stack-sm" disabled={saving}>
                <legend>Search &amp; briefing</legend>
                <div className="grid-2">
                  <div className="field">
                    <label htmlFor="eng-emb">Search mode</label>
                    <RimSelect
                      id="eng-emb"
                      ariaLabel="Search mode"
                      fullWidth
                      disabled={saving}
                      value={embeddingMode}
                      options={EMBEDDING_OPTIONS}
                      onChange={setEmbeddingMode}
                    />
                    <span className="field-hint">{EMBEDDING_HINTS[embeddingMode]}</span>
                    {summary?.embedding_status ? (
                      <span className="field-hint">Active: {summary.embedding_status}</span>
                    ) : null}
                  </div>
                  <div className="field">
                    <label htmlFor="eng-brief">Session briefing (tokens)</label>
                    <input
                      id="eng-brief"
                      name="session_start_token_budget"
                      type="number"
                      min={100}
                      max={2000}
                      step={1}
                      required
                      aria-describedby="eng-brief-hint"
                      className="input input--mono"
                      value={sessionBudget}
                      onChange={(e) => setSessionBudget(e.target.value)}
                    />
                    <span className="field-hint" id="eng-brief-hint">
                      Approximate size of the memory summary sent to an agent at session start.
                      Default 450.
                    </span>
                  </div>
                </div>
                {embeddingMode === 'api' ? (
                  <>
                    <div className="field">
                      <label htmlFor="eng-emb-model">API embedding model</label>
                      <input
                        id="eng-emb-model"
                        name="embedding_model"
                        className="input input--mono"
                        aria-describedby="eng-emb-model-hint"
                        value={embeddingModel}
                        spellCheck={false}
                        onChange={(e) => setEmbeddingModel(e.target.value)}
                      />
                      <span className="field-hint" id="eng-emb-model-hint">
                        Endpoint <span className="measure engine-model">{embeddingDestination}</span>.
                        The vector index stores 384 dimensions.
                      </span>
                    </div>
                    <div className="grid-2">
                      <div className="field">
                        <label htmlFor="eng-emb-url">Embedding Base URL (optional)</label>
                        <input
                          id="eng-emb-url"
                          name="embedding_base_url"
                          className="input input--mono"
                          placeholder="Leave blank to reuse the LLM Base URL"
                          aria-describedby="eng-emb-url-hint"
                          value={embeddingBaseUrl}
                          spellCheck={false}
                          onChange={(e) => setEmbeddingBaseUrl(e.target.value)}
                        />
                        <span className="field-hint" id="eng-emb-url-hint">
                          Override endpoint for OpenAI-compatible <code>/embeddings</code> (for example a dedicated vLLM or proxy gateway).
                        </span>
                      </div>
                      <div className="field">
                        <label htmlFor="eng-emb-key">Embedding API key (optional)</label>
                        <div className="key-row">
                          <input
                            id="eng-emb-key"
                            name="embedding_api_key"
                            type={showEmbeddingKey ? 'text' : 'password'}
                            className="input input--mono"
                            autoComplete="off"
                            aria-describedby="eng-emb-key-hint"
                            value={embeddingApiKeyInput}
                            onChange={(e) => setEmbeddingApiKeyInput(e.target.value)}
                          />
                          <button
                            type="button"
                            className="btn"
                            aria-pressed={showEmbeddingKey}
                            aria-controls="eng-emb-key"
                            onClick={() => setShowEmbeddingKey((prev) => !prev)}
                          >
                            {showEmbeddingKey ? 'Hide' : 'Show'}
                          </button>
                        </div>
                        <span className="field-hint" id="eng-emb-key-hint">
                          {embeddingBaseUrl.trim() === ''
                            ? 'Optional: when Embedding Base URL is blank, reuses your LLM API key unless set.'
                            : embeddingDestinationChanged
                              ? 'Enter credentials for the custom embedding endpoint.'
                              : settings?.has_embedding_api_key
                                ? `Blank keeps the current embedding key (${settings.embedding_api_key_masked || 'from env'}).`
                                : 'Enter an API key or env:VAR reference for this custom embedding endpoint.'}
                        </span>
                      </div>
                    </div>
                  </>
                ) : null}
              </fieldset>

              <details className="engine-advanced">
                <summary>Storage &amp; recovery</summary>
                <fieldset className="engine-fieldset grid-2" aria-label="Storage and recovery" disabled={saving}>
                  <div className="field">
                    <label htmlFor="eng-ret">Raw activity retention (days)</label>
                    <input
                      id="eng-ret"
                      name="raw_event_retention_days"
                      type="number"
                      min={1}
                      max={365}
                      step={1}
                      required
                      aria-describedby="eng-ret-hint"
                      className="input input--mono"
                      value={retentionDays}
                      onChange={(e) => setRetentionDays(e.target.value)}
                    />
                    <span className="field-hint" id="eng-ret-hint">
                      Processed activity expires after this many days. Pending activity can stay
                      twice as long. Saved memories have separate lifetimes.
                    </span>
                  </div>
                  <div className="field">
                    <label htmlFor="eng-idle">Idle time before recovery (seconds)</label>
                    <input
                      id="eng-idle"
                      name="distill_idle_seconds"
                      type="number"
                      min={15}
                      max={3600}
                      step={1}
                      required
                      aria-describedby="eng-idle-hint"
                      className="input input--mono"
                      value={idleSeconds}
                      onChange={(e) => setIdleSeconds(e.target.value)}
                    />
                    <span className="field-hint" id="eng-idle-hint">
                      Makes pending activity eligible for distillation if a session goes quiet
                      without a turn-end signal. The worker checks every 30 seconds.
                    </span>
                  </div>
                </fieldset>
              </details>
            </>
          ) : null}
        </div>
      </form>

      <section id="sec-engine-ledger" className="panel">
        <div className="panel-header">
          <h2 className="panel-title" id="usage-ledger-heading">
            Usage ledger ({usageTotal} {usageTotal === 1 ? 'entry' : 'entries'})
          </h2>
          <span className="field-hint">Click any column header to sort · distillation, embeddings, and tests</span>
        </div>
        {usageError ? (
          <div className="callout danger" style={{ margin: 'var(--space-sm)' }}>
            <span>{usageError}</span>
            <button type="button" className="btn btn-danger" onClick={() => void loadUsage()}>
              Retry
            </button>
          </div>
        ) : null}
        <section
          className="table-wrap"
          aria-labelledby="usage-ledger-heading"
        >
          <div className="visually-hidden" role="status">
            {usageSortAnnouncement}
          </div>
          {usageLoading && usage.length === 0 ? (
            <div className="skeleton-row">
              <div className="skeleton-bar skeleton-bar--wide" />
            </div>
          ) : usageError && usage.length === 0 ? null : usage.length === 0 ? (
            <div className="empty-state">
              <p>No usage recorded yet.</p>
            </div>
          ) : (
            <table>
              <caption className="visually-hidden">
                Usage ledger of distillation, API embedding, and connection test calls
              </caption>
              <thead>
                <tr>
                  <th
                    scope="col"
                    aria-sort={usageSort.col === 'time' ? usageSort.dir : undefined}
                  >
                    <button
                      type="button"
                      className="sort-btn"
                      aria-description="Sortable"
                      onClick={() => toggleUsageSort('time', 'Time')}
                    >
                      Time
                      <span className="sort-indicator" aria-hidden="true">
                        {usageSort.col === 'time'
                          ? usageSort.dir === 'ascending'
                            ? '↑'
                            : '↓'
                          : '↕'}
                      </span>
                    </button>
                  </th>
                  <th
                    scope="col"
                    aria-sort={usageSort.col === 'provider' ? usageSort.dir : undefined}
                  >
                    <button
                      type="button"
                      className="sort-btn"
                      aria-description="Sortable"
                      onClick={() => toggleUsageSort('provider', 'Provider')}
                    >
                      Provider
                      <span className="sort-indicator" aria-hidden="true">
                        {usageSort.col === 'provider'
                          ? usageSort.dir === 'ascending'
                            ? '↑'
                            : '↓'
                          : '↕'}
                      </span>
                    </button>
                  </th>
                  <th
                    scope="col"
                    aria-sort={usageSort.col === 'model' ? usageSort.dir : undefined}
                  >
                    <button
                      type="button"
                      className="sort-btn"
                      aria-description="Sortable"
                      onClick={() => toggleUsageSort('model', 'Model')}
                    >
                      Model
                      <span className="sort-indicator" aria-hidden="true">
                        {usageSort.col === 'model'
                          ? usageSort.dir === 'ascending'
                            ? '↑'
                            : '↓'
                          : '↕'}
                      </span>
                    </button>
                  </th>
                  <th
                    scope="col"
                    aria-sort={usageSort.col === 'operation' ? usageSort.dir : undefined}
                  >
                    <button
                      type="button"
                      className="sort-btn"
                      aria-description="Sortable"
                      onClick={() => toggleUsageSort('operation', 'Operation')}
                    >
                      Operation
                      <span className="sort-indicator" aria-hidden="true">
                        {usageSort.col === 'operation'
                          ? usageSort.dir === 'ascending'
                            ? '↑'
                            : '↓'
                          : '↕'}
                      </span>
                    </button>
                  </th>
                  <th
                    scope="col"
                    aria-sort={usageSort.col === 'tokens' ? usageSort.dir : undefined}
                  >
                    <button
                      type="button"
                      className="sort-btn"
                      aria-description="Sortable"
                      onClick={() => toggleUsageSort('tokens', 'Tokens')}
                    >
                      Tokens (in / out)
                      <span className="sort-indicator" aria-hidden="true">
                        {usageSort.col === 'tokens'
                          ? usageSort.dir === 'ascending'
                            ? '↑'
                            : '↓'
                          : '↕'}
                      </span>
                    </button>
                  </th>
                  <th
                    scope="col"
                    aria-sort={usageSort.col === 'cost' ? usageSort.dir : undefined}
                  >
                    <button
                      type="button"
                      className="sort-btn"
                      aria-description="Sortable"
                      onClick={() => toggleUsageSort('cost', 'Estimated cost')}
                    >
                      Estimated cost
                      <span className="sort-indicator" aria-hidden="true">
                        {usageSort.col === 'cost'
                          ? usageSort.dir === 'ascending'
                            ? '↑'
                            : '↓'
                          : '↕'}
                      </span>
                    </button>
                  </th>
                  <th scope="col">Status</th>
                </tr>
              </thead>
              <tbody>
                {sortedUsage.map((u) => (
                  <tr key={u.id}>
                    <td className="measure" title={formatUtcTime(u.created_at)}>
                      <time dateTime={u.created_at}>{formatLocalTime(u.created_at)}</time>
                    </td>
                    <td className="measure">{u.provider}</td>
                    <td className="measure">{u.model || 'none'}</td>
                    <td>{u.operation}</td>
                    <td className="measure">
                      {u.input_tokens} / {u.output_tokens}
                      {(() => {
                        const cacheLabel = formatCacheTokens(
                          u.input_tokens,
                          u.cache_read_tokens,
                          u.cache_creation_tokens,
                        );
                        return cacheLabel ? ` (${cacheLabel})` : '';
                      })()}
                    </td>
                    <td
                      className="measure"
                      title={
                        u.cost_known === false
                          ? 'Unknown model pricing (not estimated)'
                          : undefined
                      }
                    >
                      {u.cost_known === false ? '—' : formatUsd(u.estimated_cost_usd, 5)}
                    </td>
                    <td>
                      <span
                        className={`tag ${
                          u.status === 'ok'
                            ? 'ok'
                            : u.status === 'budget_blocked'
                              ? 'warn'
                              : 'danger'
                        }`}
                        title={u.error_message ?? undefined}
                      >
                        {u.status}
                      </span>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </section>
        <PaginationBar
          label="Usage ledger pages"
          page={usagePage}
          pageSize={usagePageSize}
          total={usageTotal}
          pageSizeOptions={[10, 20, 50]}
          onPageChange={setUsagePage}
          onPageSizeChange={(nextSize) => {
            setUsagePageSize(nextSize);
            setUsagePage(1);
          }}
        />
      </section>

      <div id="sec-engine-backups">
        <Suspense
          fallback={
            <section className="panel" aria-busy="true" aria-label="Loading backups and sync">
              <div className="panel-body">
                <div className="skeleton-row">
                  <div className="skeleton-bar skeleton-bar--short" />
                  <div className="skeleton-bar skeleton-bar--wide" />
                </div>
              </div>
            </section>
          }
        >
          <BackupSyncPanel
            projects={projects}
            daemonDataDir={daemon?.data_dir}
            onDataChanged={onSaved}
          />
        </Suspense>
      </div>

      <section id="sec-engine-daemon" className="panel">
        <div className="panel-header">
          <div>
            <h2 className="panel-title">Local Daemon and Auto-Start</h2>
            <p className="field-hint">
              Manage background lifecycle, login Auto-Start, and update checks.
            </p>
          </div>
          <div className="head-actions">
            <button
              type="button"
              className="btn btn-danger"
              onClick={() => setConfirmStopOpen(true)}
            >
              Stop daemon
            </button>
          </div>
        </div>

        <div className="panel-body stack">
          {daemonNotice ? (
            <div
              className={`callout ${daemonNotice.kind}`}
              role={daemonNotice.kind === 'danger' ? 'alert' : 'status'}
            >
              {daemonNotice.text}
            </div>
          ) : null}

          {daemonLoading && !daemon ? (
            <div className="skeleton-row" aria-busy="true">
              <div className="skeleton-bar skeleton-bar--short" />
              <div className="skeleton-bar skeleton-bar--wide" />
            </div>
          ) : daemon ? (
            <>
              <div className="daemon-meta-grid">
                <div className="daemon-meta-item">
                  <span className="field-hint">Endpoint and PID</span>
                  <span className="measure">
                    http://127.0.0.1:{daemon.port} · PID {daemon.pid}
                  </span>
                </div>
                <div className="daemon-meta-item">
                  <span className="field-hint">Log file</span>
                  <span className="measure">{daemon.log_path}</span>
                </div>
                <div className="daemon-meta-item">
                  <span className="field-hint">Version &amp; updates</span>
                  <div className="tag-row">
                    <span className="tag measure">v{daemon.version}</span>
                    {updateStatus?.update_available && updateStatus.latest_release ? (
                      <span className="tag accent measure">
                        v{updateStatus.latest_release.version} available
                      </span>
                    ) : updateStatus?.last_checked_at ? (
                      <span className="tag ok">Up to date</span>
                    ) : null}
                  </div>
                </div>
                <div className="daemon-meta-item">
                  <span className="field-hint">Last release check</span>
                  <span
                    className="measure"
                    title={
                      updateStatus?.last_checked_at
                        ? formatUtcTime(updateStatus.last_checked_at)
                        : undefined
                    }
                  >
                    {formatLocalTime(updateStatus?.last_checked_at)}
                  </span>
                </div>
              </div>

              {updateStatus?.check_error ? (
                <div className="callout warn" role="status">
                  <span>Last update check failed: {updateStatus.check_error}</span>
                </div>
              ) : null}

              <div className="head-actions">
                <button
                  type="button"
                  className="btn"
                  disabled={checkingUpdates}
                  aria-busy={checkingUpdates}
                  onClick={() => void handleCheckUpdates()}
                >
                  {checkingUpdates ? 'Checking...' : 'Check for updates'}
                </button>
                {updateStatus?.update_available && updateStatus.latest_release ? (
                  <button type="button" className="btn btn-primary" onClick={onOpenUpdateModal}>
                    Update to v{updateStatus.latest_release.version}
                  </button>
                ) : null}
                <button type="button" className="btn" onClick={onOpenWhatsNew}>
                  What&apos;s new
                </button>
              </div>

              <div className="stack-sm">
                <label className="rim-check-label" htmlFor="eng-autoupdate">
                  <input
                    id="eng-autoupdate"
                    type="checkbox"
                    className="rim-check"
                    checked={settings?.auto_update_check ?? true}
                    disabled={autoCheckBusy || saving || !settings}
                    onChange={(e) => void handleAutoUpdateToggle(e.target.checked)}
                  />
                  <span>Automatically check for updates every 30 minutes</span>
                </label>
                {daemon.autostart.supported ? (
                  <label className="rim-check-label" htmlFor="eng-autostart">
                    <input
                      id="eng-autostart"
                      type="checkbox"
                      className="rim-check"
                      checked={daemon.autostart.enabled}
                      disabled={autostartBusy}
                      onChange={(e) => void handleAutostartToggle(e.target.checked)}
                    />
                    <span>
                      Start Daemon automatically on login ({formatPlatformName(daemon.autostart.platform)})
                    </span>
                  </label>
                ) : null}
                <p className="field-hint">{daemon.autostart.note}</p>
                <p className="field-hint measure">
                  Terminal controls: 0x1-memory status · 0x1-memory stop · 0x1-memory logs
                </p>
              </div>
            </>
          ) : (
            <div className="empty-state">
              <p>Daemon metadata is currently unavailable.</p>
            </div>
          )}
        </div>
      </section>

      <ModalDialog
        open={confirmStopOpen}
        title="Stop background Daemon?"
        onClose={() => setConfirmStopOpen(false)}
        footer={
          <>
            <button type="button" className="btn" onClick={() => setConfirmStopOpen(false)}>
              Cancel
            </button>
            <button
              type="button"
              className="btn btn-danger"
              disabled={stopping}
              aria-busy={stopping}
              onClick={() => void handleConfirmStop()}
            >
              {stopping ? 'Stopping...' : 'Stop daemon'}
            </button>
          </>
        }
      >
        <p style={{ fontSize: 'var(--text-sm)', color: 'var(--color-ink-2)' }}>
          This Web UI, local MCP server, and AI client hooks will stop until you run{' '}
          <code className="measure">0x1-memory</code> or{' '}
          <code className="measure">npx 0x1-ai-memory</code> again in your terminal.
        </p>
      </ModalDialog>
    </div>
  );
}
