import { useEffect, useMemo, useRef, useState, type FormEvent } from 'react';
import {
  api,
  formatLocalClock,
  formatLocalDayKey,
  formatLocalDayLabel,
  formatLocalTime,
  formatUsd,
  formatUtcTime,
} from '../api';
import { ClientHealthStrip, SessionUsageRowMeta } from '../components/ClientHealthStrip';
import { cacheHitPercent } from '../controllers/clientUsageModel';
import {
  IconBolt,
  IconChevronDown,
  IconFile,
  IconPanelRight,
  IconPause,
  IconPin,
  IconPlay,
  IconTag,
} from '../components/Icons';
import { MemoryInspectorDrawer } from '../components/MemoryInspectorDrawer';
import { ModalDialog } from '../components/ModalDialog';
import { PaginationBar } from '../components/PaginationBar';
import { RimSelect } from '../components/RimSelect';
import {
  aggregateTail,
  buildClientFilterOptions,
  computeBudgetMeter,
  deferredReasonLabel,
  EVENT_LABELS,
  groupMemories,
  MEM_PAGE_SIZE,
  pickDefaultTargetProject,
  PRIVACY_OPTIONS,
  SCOPE_OPTIONS,
  SESSIONS_PAGE_SIZE,
  type StreamGroupMode,
  type TailFilter,
  TYPE_OPTIONS,
  viaHost,
} from '../controllers/streamModel';
import { useStreamData } from '../controllers/useStreamData';
import type {
  ClientConnection,
  MemoryHit,
  Project,
  SessionSummary,
  UsageSummary,
} from '../types';
import type { Tab } from '../App';

interface StreamPageProps {
  summary: UsageSummary | null;
  projects: Project[];
  connections: ClientConnection[];
  sseMemoryTick: number;
  sseSessionTick: number;
  sseTailTick: number;
  loading: boolean;
  onRefresh: () => Promise<void>;
  onNavigate: (tab: Tab, queryParams?: Record<string, string>) => void;
}

function NewItemsBanner({
  visible,
  label,
  buttonText,
  onBack,
}: {
  visible: boolean;
  label: string;
  buttonText: string;
  onBack: () => void;
}) {
  if (!visible) return null;
  return (
    <div className="stream-new-banner" role="status">
      <span>{label}</span>
      <button type="button" className="btn-subtle" onClick={onBack}>
        {buttonText}
      </button>
    </div>
  );
}

export function StreamPage({
  summary,
  projects,
  connections,
  sseMemoryTick,
  sseSessionTick,
  sseTailTick,
  loading,
  onRefresh,
  onNavigate,
}: StreamPageProps) {
  const [projectFilter, setProjectFilter] = useState('');
  const [clientFilter, setClientFilter] = useState('');
  const [groupMode, setGroupMode] = useState<StreamGroupMode>('day');
  const [railVisible, setRailVisible] = useState(true);
  const [collapsedGroups, setCollapsedGroups] = useState<Record<string, boolean>>({});
  const [selectedMemoryId, setSelectedMemoryId] = useState<string | null>(null);

  const [actionNotice, setActionNotice] = useState<{ kind: 'ok' | 'danger'; text: string } | null>(
    null,
  );
  const [pendingPauseProject, setPendingPauseProject] = useState<Project | null>(null);
  const [privacyBusy, setPrivacyBusy] = useState(false);
  const cancelPauseRef = useRef<HTMLButtonElement | null>(null);
  const [distillingId, setDistillingId] = useState<string | null>(null);
  const [failedActionId, setFailedActionId] = useState<string | null>(null);
  const [flushing, setFlushing] = useState(false);
  const [tailFilter, setTailFilter] = useState<TailFilter>('signal');
  const [hideEmptySessions, setHideEmptySessions] = useState(false);

  const {
    memHits,
    setMemHits,
    memTotal,
    memLoading,
    memError,
    memPage,
    memHasNew,
    setMemPage,
    markMemNew,
    loadMemories,
    sessions,
    sessionsTotal,
    sessionsLoading,
    sessionsError,
    sessionsPage,
    sessionsHasNew,
    setSessionsPage,
    loadSessions,
    rawEvents,
    tailNextCursor,
    tailTotal,
    tailLoading,
    tailLoadingMore,
    tailError,
    tailOlderLoaded,
    tailHasNew,
    tailPaused,
    toggleTailPaused,
    loadTail,
    loadOlderTail,
  } = useStreamData({
    projectFilter,
    clientFilter,
    hideEmptySessions,
    tailFilter,
    railVisible,
    sseMemoryTick,
    sseSessionTick,
    sseTailTick,
  });

  const [saveOpen, setSaveOpen] = useState(false);
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [title, setTitle] = useState('');
  const [summaryText, setSummaryText] = useState('');
  const [content, setContent] = useState('');
  const [memType, setMemType] = useState('decision');
  const [scope, setScope] = useState<'project' | 'global'>('project');
  const [targetProject, setTargetProject] = useState('');

  const { budgetPct, hasDailyLimit, meterClass } = computeBudgetMeter(summary);

  const filtered = memHits;

  const sessionMap = useMemo(() => {
    const map = new Map<string, SessionSummary>();
    for (const s of sessions) map.set(s.id, s);
    return map;
  }, [sessions]);

  const groupedMemories = useMemo(
    () =>
      groupMemories(filtered, groupMode, sessionMap, {
        dayKey: formatLocalDayKey,
        dayLabel: formatLocalDayLabel,
        clock: formatLocalClock,
      }),
    [filtered, groupMode, sessionMap],
  );

  const displayedTail = useMemo(() => aggregateTail(rawEvents), [rawEvents]);

  const activeProjectObj = projects.find((p) => p.id === projectFilter);
  const projectFilterOptions = [
    { value: '', label: 'All projects' },
    ...projects.map((p) => ({ value: p.id, label: p.name, meta: p.privacy_mode })),
  ];
  const clientFilterOptions = useMemo(() => buildClientFilterOptions(connections), [connections]);
  const hasStreamFilter = Boolean(projectFilter || clientFilter);
  const hasAnyMemories = (summary?.total_memories ?? 0) > 0;
  const clearStreamFilters = () => {
    setProjectFilter('');
    setClientFilter('');
  };
  const defaultTargetProject = pickDefaultTargetProject(projects);
  const projectTargetOptions = projects.map((p) => ({ value: p.id, label: p.name }));
  const totalRecalls = summary?.total_recalls ?? 0;
  const hasAnyPending =
    (summary?.pending_raw_events ?? 0) > 0 || sessions.some((s) => s.pending_events > 0);
  const isZeroLlm = !summary || summary.active_provider === 'none';

  const effectiveScope = projects.length === 0 ? 'global' : scope;
  const availableScopeOptions =
    projects.length === 0 ? SCOPE_OPTIONS.filter((o) => o.value === 'global') : SCOPE_OPTIONS;

  async function handleSave(e: FormEvent) {
    e.preventDefault();
    if (!title.trim() || !summaryText.trim() || !content.trim()) return;
    setSaving(true);
    setSaveError(null);
    try {
      await api.createMemory({
        scope: effectiveScope,
        project_id:
          effectiveScope === 'project'
            ? targetProject || projectFilter || defaultTargetProject || null
            : null,
        memory_type: memType,
        title: title.trim(),
        summary: summaryText.trim(),
        content: content.trim(),
      });
      setTitle('');
      setSummaryText('');
      setContent('');
      setSaveOpen(false);
      await onRefresh();
      if (memPage === 1) await loadMemories();
      else markMemNew();
    } catch (err) {
      setSaveError(err instanceof Error ? err.message : 'Failed to save memory');
    } finally {
      setSaving(false);
    }
  }

  useEffect(() => {
    if (actionNotice?.kind !== 'ok') return;
    const t = window.setTimeout(() => setActionNotice(null), 4000);
    return () => window.clearTimeout(t);
  }, [actionNotice]);

  useEffect(() => {
    if (pendingPauseProject) {
      cancelPauseRef.current?.focus();
    }
  }, [pendingPauseProject]);

  async function applyPrivacyChange(project: Project, mode: string) {
    setPrivacyBusy(true);
    setActionNotice(null);
    try {
      await api.setProjectPrivacy(project.id, mode);
      await onRefresh();
      const label = PRIVACY_OPTIONS.find((o) => o.value === mode)?.label ?? mode;
      setActionNotice({ kind: 'ok', text: `Privacy for ${project.name} set to ${label}.` });
      if (mode === 'paused') setPendingPauseProject(null);
    } catch (err) {
      setActionNotice({
        kind: 'danger',
        text: err instanceof Error ? err.message : 'Failed to update project privacy',
      });
    } finally {
      setPrivacyBusy(false);
    }
  }

  function handlePrivacySelect(project: Project, mode: string) {
    if (mode === project.privacy_mode) return;
    if (mode === 'paused') {
      setPendingPauseProject(project);
      return;
    }
    void applyPrivacyChange(project, mode);
  }

  async function handleTogglePin(m: MemoryHit) {
    const nextStatus = m.status === 'pinned' ? 'active' : 'pinned';
    setActionNotice(null);
    try {
      await api.updateMemory(m.id, { status: nextStatus });
      setMemHits((prev) =>
        prev.map((hit) => (hit.id === m.id ? { ...hit, status: nextStatus } : hit)),
      );
      await onRefresh();
      if (memPage === 1) await loadMemories();
      setActionNotice({
        kind: 'ok',
        text: `${nextStatus === 'pinned' ? 'Pinned' : 'Unpinned'} "${m.title}".`,
      });
    } catch (err) {
      setActionNotice({
        kind: 'danger',
        text: err instanceof Error ? err.message : 'Failed to update pin state',
      });
    }
  }

  async function handleDistillSession(sid: string) {
    setDistillingId(sid);
    setActionNotice(null);
    try {
      await api.distillSession(sid);
      await Promise.all([onRefresh(), loadSessions(), loadTail()]);
    } catch (err) {
      setActionNotice({
        kind: 'danger',
        text: err instanceof Error ? err.message : 'Failed to queue distillation',
      });
    } finally {
      setDistillingId(null);
    }
  }

  async function handleRetryFailedBatch(sid: string) {
    setFailedActionId(sid);
    setActionNotice(null);
    try {
      const res = await api.retrySessionFailed(sid);
      await Promise.all([onRefresh(), loadSessions(), loadTail()]);
      setActionNotice(
        res.retried
          ? {
              kind: 'ok',
              text: `Marked ${res.events} Failed Raw Event(s) Pending for immediate Retry.`,
            }
          : { kind: 'ok', text: 'No blocking Failed batch remained for that session.' },
      );
    } catch (err) {
      setActionNotice({
        kind: 'danger',
        text: err instanceof Error ? err.message : 'Failed to retry batch',
      });
    } finally {
      setFailedActionId(null);
    }
  }

  async function handleDiscardFailedBatch(sid: string) {
    setFailedActionId(sid);
    setActionNotice(null);
    try {
      const res = await api.discardSessionFailed(sid);
      await Promise.all([onRefresh(), loadSessions(), loadTail()]);
      setActionNotice(
        res.discarded
          ? { kind: 'ok', text: `Discarded ${res.events} Failed Raw Event(s). Later batches can proceed.` }
          : { kind: 'ok', text: 'No blocking Failed batch remained for that session.' },
      );
    } catch (err) {
      setActionNotice({
        kind: 'danger',
        text: err instanceof Error ? err.message : 'Failed to discard batch',
      });
    } finally {
      setFailedActionId(null);
    }
  }

  async function handleFlushPending() {
    setFlushing(true);
    setActionNotice(null);
    try {
      await api.distillFlush();
      await Promise.all([onRefresh(), loadSessions(), loadTail()]);
    } catch (err) {
      setActionNotice({
        kind: 'danger',
        text: err instanceof Error ? err.message : 'Failed to flush pending events',
      });
    } finally {
      setFlushing(false);
    }
  }

  return (
    <div>
      <div className="page-head">
        <div>
          <h1 className="page-title">Live cross-agent stream</h1>
          <p className="page-subtitle">
            Real-time capture and shared memory across Claude Code, Codex, Antigravity and OpenCode.
          </p>
        </div>
        <div className="head-actions">
          <button type="button" className="btn" onClick={() => onNavigate('connections')}>
            Connect AI clients
          </button>
          <button type="button" className="btn btn-primary" onClick={() => setSaveOpen(true)}>
            Save memory
          </button>
        </div>
      </div>

      <section className="metrics-strip" aria-label="Live telemetry and budget meter">
        <button type="button" className="metric-cell" onClick={() => onNavigate('engine')}>
          <div className="metric-head">
            <span className="metric-label">Spend (today / all-time)</span>
            <div className="metric-value">
              {loading && !summary ? (
                '—'
              ) : (
                <>
                  {formatUsd(summary?.today_cost_usd)}
                  <span className="metric-unit">USD</span>
                </>
              )}
            </div>
          </div>
          <div>
            {summary ? (
              <div className="kv-grid">
                <span className="kv-pair">
                  <span className="kv-k">Today</span>
                  <span className="kv-v">
                    {summary.today_total_tokens.toLocaleString()} /{' '}
                    {summary.daily_token_cap > 0
                      ? summary.daily_token_cap.toLocaleString()
                      : 'Unlimited'}{' '}
                    tok
                  </span>
                </span>
                {(() => {
                  const hit = cacheHitPercent(
                    summary.today_input_tokens,
                    summary.today_cache_read_tokens,
                    summary.today_cache_creation_tokens,
                  );
                  return hit !== null ? (
                    <span className="kv-pair">
                      <span className="kv-k">Cache</span>
                      <span className="kv-v kv-v--ok">{hit}% hit</span>
                    </span>
                  ) : null;
                })()}
                <span className="kv-pair">
                  <span className="kv-k">All-time</span>
                  <span className="kv-v">
                    {formatUsd(summary.all_time_cost_usd)} (
                    {(summary.all_time_total_tokens ?? 0).toLocaleString()} tok)
                  </span>
                </span>
              </div>
            ) : (
              <span className="metric-sub measure">
                {loading ? 'Loading telemetry…' : 'Daily limits unavailable'}
              </span>
            )}
            {hasDailyLimit ? <div className="meter-row">
              <div
                className="meter-track"
                role="progressbar"
                aria-valuenow={budgetPct}
                aria-valuemin={0}
                aria-valuemax={100}
                aria-label="Daily budget used"
              >
                <div className={`meter-fill ${meterClass}`} style={{ width: `${budgetPct}%` }} />
              </div>
              <span className="meter-pct measure">{budgetPct}%</span>
            </div> : null}
          </div>
        </button>

        <button type="button" className="metric-cell" onClick={() => onNavigate('engine')}>
          <div className="metric-head">
            <span className="metric-label">Memory engine</span>
            <div className={`metric-value${isZeroLlm ? ' metric-value--muted' : ''}`}>
              {loading && !summary ? '—' : (summary?.active_provider ?? 'none')}
            </div>
          </div>
          <span className="metric-sub">
            {loading && !summary
              ? 'Loading engine…'
              : isZeroLlm
                ? 'Zero-LLM safe mode ($0)'
                : `${summary?.active_model} (zero silent fallback)`}
          </span>
        </button>

        <button type="button" className="metric-cell" onClick={() => onNavigate('memories')}>
          <div className="metric-head">
            <span className="metric-label">Active memories</span>
            <div className="metric-value">
              {loading && !summary ? '—' : (summary?.total_memories ?? 0).toLocaleString()}
            </div>
          </div>
          {loading && !summary ? (
            <span className="metric-sub measure">Loading counts…</span>
          ) : (
            <div className="kv-grid">
              <span className="kv-pair">
                <span className="kv-k">Projects</span>
                <span className="kv-v">{summary?.total_projects ?? 0}</span>
              </span>
              <span className="kv-pair">
                <span className="kv-k">Recalls</span>
                <span className="kv-v kv-v--ok">{totalRecalls.toLocaleString()}</span>
              </span>
              <span className="kv-pair">
                <span className="kv-k">Pending</span>
                <span
                  className={`kv-v ${(summary?.pending_raw_events ?? 0) > 0 ? 'kv-v--warn' : ''}`}
                >
                  {summary?.pending_raw_events ?? 0}
                </span>
              </span>
              {(summary?.deferred_raw_events ?? 0) > 0 ? (
                <span className="kv-pair">
                  <span className="kv-k">Deferred</span>
                  <span className="kv-v kv-v--warn">{summary?.deferred_raw_events}</span>
                </span>
              ) : null}
              <span className="kv-pair">
                <span className="kv-k">Failed</span>
                <span
                  className={`kv-v ${(summary?.failed_raw_events ?? 0) > 0 ? 'kv-v--danger' : ''}`}
                >
                  {summary?.failed_raw_events ?? 0}
                </span>
              </span>
            </div>
          )}
        </button>
      </section>

      <ClientHealthStrip
        stats={summary?.client_usage_by_client ?? []}
        loading={loading && !summary}
        activeClient={clientFilter}
        onSelectClient={setClientFilter}
        onRetry={() => void onRefresh()}
      />

      {summary?.budget_exhausted ? (
        <div className="callout danger" role="alert" style={{ marginBottom: 'var(--space-md)' }}>
          <span>
            Daily budget cap reached ({summary.today_blocked} distillation calls blocked, zero
            silent fallback to coding subscriptions).
          </span>
          <button type="button" className="btn" onClick={() => onNavigate('engine')}>
            Adjust budget
          </button>
        </div>
      ) : null}

      {(summary?.deferred_raw_events ?? 0) > 0 ? (
        <div className="callout warn" role="status" style={{ marginBottom: 'var(--space-md)' }}>
          <span>
            <strong>{summary?.deferred_raw_events ?? 0}</strong>{' '}
            {(summary?.deferred_raw_events ?? 0) === 1 ? 'Raw Event is' : 'Raw Events are'}{' '}
            Deferred — {deferredReasonLabel(summary?.deferred_reason)}. They resume automatically
            when the blocking condition clears.
            {summary?.deferred_reason === 'no_provider'
              ? ' Configure a provider in Engine to distill them.'
              : ''}
          </span>
        </div>
      ) : null}

      {(summary?.failed_raw_events ?? 0) > 0 ? (
        <div className="callout danger" role="alert" style={{ marginBottom: 'var(--space-md)' }}>
          <span>
            <strong>{summary?.failed_raw_events ?? 0}</strong>{' '}
            {(summary?.failed_raw_events ?? 0) === 1 ? 'Raw Event is' : 'Raw Events are'} Failed
            and blocking later batches in their session
            {summary?.failed_reason ? `: ${summary.failed_reason}` : '.'} Retry or Discard the
            blocking batch in Sessions below.
          </span>
        </div>
      ) : null}

      <div className="toolbar">
        <RimSelect
          ariaLabel="Filter by project"
          value={projectFilter}
          options={projectFilterOptions}
          onChange={setProjectFilter}
        />

        <RimSelect
          ariaLabel="Filter by AI client"
          value={clientFilter}
          options={clientFilterOptions}
          onChange={setClientFilter}
        />

        <fieldset className="seg-group" aria-label="Group stream memories">
          {(
            [
              ['day', 'By Day'],
              ['session', 'By Session'],
              ['flat', 'Flat'],
            ] as const
          ).map(([mode, label]) => (
            <button
              key={mode}
              type="button"
              className="seg-btn"
              aria-pressed={groupMode === mode}
              onClick={() => setGroupMode(mode)}
            >
              {label}
            </button>
          ))}
        </fieldset>

        {activeProjectObj ? (
          <div style={{ display: 'flex', alignItems: 'center', gap: 'var(--space-xs)' }}>
            <span className="field-hint">Privacy</span>
            <RimSelect
              id="proj-privacy"
              ariaLabel="Project privacy mode"
              value={activeProjectObj.privacy_mode}
              options={PRIVACY_OPTIONS}
              onChange={(mode) => handlePrivacySelect(activeProjectObj, mode)}
            />
          </div>
        ) : null}

        {hasStreamFilter ? (
          <button type="button" className="btn" onClick={clearStreamFilters}>
            Clear filters
          </button>
        ) : null}

        <button
          type="button"
          className="btn"
          style={{ marginLeft: 'auto' }}
          aria-pressed={railVisible}
          onClick={() => setRailVisible((v) => !v)}
        >
          <IconPanelRight size={14} />
          {railVisible ? 'Hide pipeline' : 'Show pipeline'}
        </button>
      </div>

      {actionNotice ? (
        <div
          className={`callout ${actionNotice.kind}`}
          role={actionNotice.kind === 'danger' ? 'alert' : 'status'}
          style={{ marginBottom: 'var(--space-md)' }}
        >
          <span>{actionNotice.text}</span>
          <button type="button" className="btn-subtle" onClick={() => setActionNotice(null)}>
            Dismiss
          </button>
        </div>
      ) : null}

      <div className={railVisible ? 'stream-layout' : ''}>
        <section className="panel" aria-label="Recent cross-agent memories">
          <div className="panel-header">
            <h2 className="panel-title">Recent memories ({memTotal})</h2>
            <button type="button" className="btn btn-ghost" onClick={() => onNavigate('memories')}>
              Search &amp; graph
            </button>
          </div>

          <NewItemsBanner
            visible={memHasNew && memPage > 1}
            label={`New memories arrived while reading page ${memPage}.`}
            buttonText="New memories — back to page 1"
            onBack={() => setMemPage(1)}
          />

          {memError ? (
            <div className="callout danger" role="alert" style={{ margin: 'var(--space-sm)' }}>
              <span>{memError}</span>
              <button type="button" className="btn btn-danger" onClick={() => void loadMemories()}>
                Retry
              </button>
            </div>
          ) : null}

          {(loading || memLoading) && filtered.length === 0 ? (
            <div aria-busy="true">
              <span className="visually-hidden">Loading memories</span>
              {[0, 1, 2].map((i) => (
                <div key={i} className="skeleton-row">
                  <div className="skeleton-bar skeleton-bar--short" />
                  <div className="skeleton-bar skeleton-bar--wide" />
                </div>
              ))}
            </div>
          ) : memError && filtered.length === 0 ? null : filtered.length === 0 ? (
            hasStreamFilter || hasAnyMemories ? (
              <div className="empty-state">
                <p>No results for this filter.</p>
                <div className="head-actions">
                  <button type="button" className="btn" onClick={clearStreamFilters}>
                    Clear filters
                  </button>
                </div>
              </div>
            ) : (
              <div className="empty-state">
                <p>
                  No memories recorded yet. Connect Claude Code, Codex, Antigravity or OpenCode,
                  or save a decision directly.
                </p>
                <span className="field-hint measure">
                  Local MCP ready at {window.location.origin}/mcp
                </span>
                <div className="head-actions">
                  <button
                    type="button"
                    className="btn btn-primary"
                    onClick={() => onNavigate('onboarding')}
                  >
                    Open onboarding
                  </button>
                  <button type="button" className="btn" onClick={() => setSaveOpen(true)}>
                    Save first memory
                  </button>
                </div>
              </div>
            )
          ) : (
            <div>
              {groupedMemories.map((group) => {
                const isCollapsed = Boolean(collapsedGroups[group.key]);
                return (
                  <div key={group.key} className="group-block">
                    {groupMode !== 'flat' ? (
                      <button
                        type="button"
                        className="group-head"
                        aria-expanded={!isCollapsed}
                        onClick={() =>
                          setCollapsedGroups((prev) => ({
                            ...prev,
                            [group.key]: !prev[group.key],
                          }))
                        }
                      >
                        <span className="group-head-left">
                          <IconChevronDown size={13} className="group-chevron" />
                          <span>{group.label}</span>
                        </span>
                        <span className="tag measure">{group.items.length}</span>
                      </button>
                    ) : null}

                    {!isCollapsed ? (
                      <ul className="ledger">
                        {group.items.map((m) => (
                          <li
                            key={m.id}
                            className="ledger-row ledger-row--clickable"
                            data-selected={selectedMemoryId === m.id}
                          >
                            <div className="ledger-summary">
                              <div className="ledger-client">
                                <span className={`tag ${m.source_client}`}>{m.source_client}</span>
                                <span className="field-hint">{m.memory_type}</span>
                              </div>

                              <div className="ledger-main">
                                <h3 className="ledger-title">
                                  <button
                                    type="button"
                                    className="ledger-row-trigger"
                                    onClick={() => setSelectedMemoryId(m.id)}
                                  >
                                    {m.title}
                                  </button>
                                </h3>
                                <p className="ledger-desc">{m.summary}</p>
                                <div className="tag-row">
                                  {m.status === 'pinned' ? (
                                    <span className="tag accent">pinned</span>
                                  ) : null}
                                  {m.corrections?.length ? (
                                    <span className="tag warn">
                                        {m.status === 'pinned' ? 'still valid?' : 'possibly outdated'}
                                      </span>
                                  ) : null}
                                  <span className="meta-item">
                                    {m.scope === 'global'
                                      ? 'global'
                                      : (m.project_name ?? m.source_client)}
                                  </span>
                                  {m.recall_count > 0 ? (
                                    <span className="meta-item meta-item--ok measure">
                                      recalled {m.recall_count}x
                                    </span>
                                  ) : null}
                                  {m.tags.slice(0, 3).map((t) => (
                                    <button
                                      key={t}
                                      type="button"
                                      className="chip"
                                      onClick={() => {
                                        onNavigate('memories', { tag: t });
                                      }}
                                    >
                                      <IconTag size={10} />
                                      <span className="chip-label">{t}</span>
                                    </button>
                                  ))}
                                  {m.tags.length > 3 ? (
                                    <span className="field-hint measure">
                                      +{m.tags.length - 3}
                                    </span>
                                  ) : null}
                                  {m.files.slice(0, 2).map((f) => (
                                    <button
                                      key={f}
                                      type="button"
                                      className="chip chip--file"
                                      onClick={() => {
                                        onNavigate('memories', { file: f });
                                      }}
                                    >
                                      <IconFile size={10} />
                                      <span className="chip-label">{f}</span>
                                    </button>
                                  ))}
                                  {m.files.length > 2 ? (
                                    <span className="field-hint measure">
                                      +{m.files.length - 2} files
                                    </span>
                                  ) : null}
                                </div>
                              </div>

                              <div className="ledger-aside">
                                <time
                                  className="field-hint measure"
                                  dateTime={m.updated_at}
                                  title={formatUtcTime(m.updated_at)}
                                >
                                  {formatLocalTime(m.updated_at)}
                                </time>
                                <button
                                  type="button"
                                  className="btn-subtle"
                                  onClick={() => void handleTogglePin(m)}
                                >
                                  <IconPin size={11} />
                                  {m.status === 'pinned' ? 'Unpin' : 'Pin'}
                                </button>
                              </div>
                            </div>
                          </li>
                        ))}
                      </ul>
                    ) : null}
                  </div>
                );
              })}
            </div>
          )}

          <PaginationBar
            label="Recent memories pages"
            page={memPage}
            pageSize={MEM_PAGE_SIZE}
            total={memTotal}
            onPageChange={setMemPage}
          />
        </section>

        {railVisible ? (
          <aside className="stream-rail" aria-label="Live capture and distillation pipeline">
            <section className="panel">
              <div className="panel-header">
                <h2 className="panel-title">Sessions &amp; queue ({sessionsTotal})</h2>
                <div className="head-actions">
                  <button
                    type="button"
                    className="btn-subtle"
                    aria-pressed={hideEmptySessions}
                    onClick={() => setHideEmptySessions((prev) => !prev)}
                  >
                    Hide empty
                  </button>
                  {hasAnyPending && !isZeroLlm ? (
                    <button
                      type="button"
                      className="btn-subtle"
                      disabled={flushing}
                      onClick={() => void handleFlushPending()}
                    >
                      <IconBolt size={12} />
                      {flushing ? 'Flushing...' : 'Flush pending'}
                    </button>
                  ) : null}
                </div>
              </div>

              <NewItemsBanner
                visible={sessionsHasNew && sessionsPage > 1}
                label={`New activity while on page ${sessionsPage}.`}
                buttonText="New activity — back to page 1"
                onBack={() => setSessionsPage(1)}
              />

              {sessionsError ? (
                <div className="callout danger" style={{ margin: 'var(--space-sm)' }} role="alert">
                  <span>{sessionsError}</span>
                  <button
                    type="button"
                    className="btn btn-danger"
                    onClick={() => void loadSessions()}
                  >
                    Retry
                  </button>
                </div>
              ) : null}

              {sessionsLoading && sessions.length === 0 ? (
                <div className="skeleton-row">
                  <div className="skeleton-bar skeleton-bar--wide" />
                </div>
              ) : sessionsError && sessions.length === 0 ? null : sessions.length === 0 ? (
                <div className="empty-state" style={{ paddingBlock: 'var(--space-lg)' }}>
                  <p>
                    {hasStreamFilter || hideEmptySessions
                      ? 'No sessions match the current filters.'
                      : 'No sessions captured yet.'}
                  </p>
                  {hasStreamFilter || hideEmptySessions ? (
                    <div className="head-actions">
                      {hideEmptySessions ? (
                        <button
                          type="button"
                          className="btn"
                          onClick={() => setHideEmptySessions(false)}
                        >
                          Show empty sessions
                        </button>
                      ) : null}
                      {hasStreamFilter ? (
                        <button type="button" className="btn" onClick={clearStreamFilters}>
                          Clear filters
                        </button>
                      ) : null}
                    </div>
                  ) : null}
                </div>
              ) : (
                <ul className="session-list">
                  {sessions.map((s) => (
                    <li key={s.id} className="session-row">
                      <div className="session-row-top">
                        <div className="tag-row">
                          <span className={`tag ${s.source_client}`}>{s.source_client}</span>
                          {s.host ? (
                            <span className="field-hint">{viaHost(s.host).trim()}</span>
                          ) : null}
                          <span style={{ fontSize: 'var(--text-sm)', fontWeight: 500 }}>
                            {s.project_name ?? 'workspace'}
                          </span>
                          {s.branch ? <span className="tag measure">{s.branch}</span> : null}
                        </div>
                        <span className={`tag ${s.status === 'active' ? 'ok' : ''}`}>
                          {s.status}
                        </span>
                      </div>

                      <div className="session-row-meta" style={{ flexDirection: 'column', alignItems: 'stretch', gap: 6 }}>
                        <div className="session-kv">
                          <span className="kv-pair">
                            <span className="kv-k">Pending</span>
                            <span className={`kv-v ${s.pending_events > 0 ? 'kv-v--warn' : ''}`}>
                              {s.pending_events}
                            </span>
                          </span>
                          <span className="kv-pair">
                            <span className="kv-k">Memories</span>
                            <span className="kv-v">{s.memory_count}</span>
                          </span>
                          <span className="kv-pair">
                            <span className="kv-k">Started</span>
                            <span className="kv-v">
                              <time dateTime={s.started_at} title={formatUtcTime(s.started_at)}>
                                {formatLocalClock(s.started_at)}
                              </time>
                            </span>
                          </span>
                          <span className="kv-pair">
                            <span className="kv-k">Last</span>
                            <span className="kv-v">
                              <time dateTime={s.last_turn_at} title={formatUtcTime(s.last_turn_at)}>
                                {formatLocalClock(s.last_turn_at)}
                              </time>
                            </span>
                          </span>
                          {s.deferred_events && s.deferred_events > 0 ? (
                            <span className="kv-pair" style={{ gridColumn: '1 / -1' }}>
                              <span className="kv-k">Deferred</span>
                              <span className="kv-v kv-v--warn">
                                {s.deferred_events} ({deferredReasonLabel(s.deferred_reason)})
                              </span>
                            </span>
                          ) : null}
                          {s.failed_events && s.failed_events > 0 ? (
                            <span className="kv-pair" style={{ gridColumn: '1 / -1' }}>
                              <span className="kv-k">Failed</span>
                              <span className="kv-v kv-v--danger">
                                {s.failed_events} blocking
                              </span>
                            </span>
                          ) : null}
                        </div>
                        {s.failed_events && s.failed_events > 0 ? (
                          <div className="tag-row">
                            <button
                              type="button"
                              className="btn-subtle"
                              disabled={failedActionId === s.id}
                              onClick={() => void handleRetryFailedBatch(s.id)}
                            >
                              {failedActionId === s.id ? 'Working...' : 'Retry'}
                            </button>
                            <button
                              type="button"
                              className="btn-subtle"
                              style={{ color: 'var(--color-error)' }}
                              disabled={failedActionId === s.id}
                              onClick={() => void handleDiscardFailedBatch(s.id)}
                            >
                              Discard
                            </button>
                          </div>
                        ) : s.pending_events > 0 && !isZeroLlm ? (
                          <div className="head-actions">
                            <button
                              type="button"
                              className="btn-subtle"
                              disabled={distillingId === s.id}
                              onClick={() => void handleDistillSession(s.id)}
                            >
                              <IconBolt size={11} />
                              {distillingId === s.id ? 'Starting...' : 'Distill now'}
                            </button>
                          </div>
                        ) : null}
                      </div>

                      {s.failed_events && s.failed_events > 0 && s.failed_reason ? (
                        <div
                          className="field-hint"
                          style={{ color: 'var(--color-error)', marginTop: 'var(--space-2xs)' }}
                          title={s.failed_reason}
                        >
                          Failed: {s.failed_reason}
                        </div>
                      ) : null}

                      <SessionUsageRowMeta session={s} />
                    </li>
                  ))}
                </ul>
              )}

              <PaginationBar
                label="Sessions pages"
                page={sessionsPage}
                pageSize={SESSIONS_PAGE_SIZE}
                total={sessionsTotal}
                onPageChange={setSessionsPage}
              />
            </section>

            <section className="panel">
              <div className="panel-header">
                <h2 className="panel-title">Live event tail ({tailTotal})</h2>
                <button
                  type="button"
                  className="btn-subtle"
                  aria-pressed={tailPaused}
                  onClick={toggleTailPaused}
                >
                  {tailPaused ? <IconPlay size={12} /> : <IconPause size={12} />}
                  {tailPaused ? 'Resume' : 'Pause'}
                </button>
              </div>

              <NewItemsBanner
                visible={tailHasNew && tailOlderLoaded}
                label="New events arrived while reading older history."
                buttonText="Show latest"
                onBack={() => void loadTail()}
              />

              {tailError ? (
                <div className="callout danger" style={{ margin: 'var(--space-sm)' }} role="alert">
                  <span>{tailError}</span>
                  <button type="button" className="btn btn-danger" onClick={() => void loadTail()}>
                    Retry
                  </button>
                </div>
              ) : null}

              <div
                className="panel-header"
                style={{
                  background: 'var(--color-paper-3)',
                  borderBottomColor: 'var(--color-rule-2)',
                  paddingBlock: 'var(--space-xs)',
                }}
              >
                <fieldset className="seg-group seg-group--tail" aria-label="Filter live event tail">
                  {(
                    [
                      ['signal', 'Signal'],
                      ['distill', 'Distill'],
                      ['recall', 'Recall'],
                      ['all', 'All'],
                    ] as const
                  ).map(([kind, label]) => (
                    <button
                      key={kind}
                      type="button"
                      className="seg-btn"
                      aria-pressed={tailFilter === kind}
                      onClick={() => setTailFilter(kind)}
                    >
                      {label}
                    </button>
                  ))}
                </fieldset>
              </div>

              {tailLoading && displayedTail.length === 0 ? (
                <div className="skeleton-row" aria-busy="true">
                  <div className="skeleton-bar skeleton-bar--short" />
                  <div className="skeleton-bar skeleton-bar--wide" />
                </div>
              ) : tailError && displayedTail.length === 0 ? null : displayedTail.length === 0 ? (
                <div className="empty-state" style={{ paddingBlock: 'var(--space-lg)' }}>
                  <p>
                    {hasStreamFilter || tailFilter !== 'signal'
                      ? 'No results for this filter.'
                      : 'Waiting for hook or MCP activity.'}
                  </p>
                  {hasStreamFilter || tailFilter !== 'signal' ? (
                    <button
                      type="button"
                      className="btn"
                      onClick={() => {
                        clearStreamFilters();
                        setTailFilter('signal');
                      }}
                    >
                      Clear filters
                    </button>
                  ) : null}
                </div>
              ) : (
                <ul className="event-tail">
                  {displayedTail.map(({ key, item, repeatCount }) => {
                    const isErr =
                      item.event_type === 'tool_error' ||
                      (item.event_type === 'distill_result' && item.preview.startsWith('Failed:'));
                    const isGood =
                      item.event_type === 'recall' ||
                      (item.event_type === 'distill_result' && !item.preview.startsWith('Failed:'));
                    return (
                      <li key={key} className="event-row">
                        <div className="event-row-top">
                          <div className="tag-row">
                            <span className={`tag ${item.source_client}`}>
                              {item.source_client}
                            </span>
                            <span
                              className={`tag ${isErr ? 'danger' : isGood ? 'ok' : ''}`}
                            >
                              {item.tool_name ??
                                EVENT_LABELS[item.event_type] ??
                                item.event_type}
                              {repeatCount > 1 ? ` x${repeatCount}` : ''}
                            </span>
                            {item.state === 'failed' ? (
                              <span
                                className="tag danger"
                                title={item.failure_reason ?? 'Failed Distillation Batch'}
                              >
                                Failed
                              </span>
                            ) : item.state === 'deferred' ? (
                              <span
                                className="tag warn"
                                title={deferredReasonLabel(item.deferred_reason)}
                              >
                                Deferred
                              </span>
                            ) : item.state === 'discarded' ? (
                              <span className="tag">Discarded</span>
                            ) : null}
                          </div>
                          <time
                            className="field-hint measure"
                            dateTime={item.created_at}
                            title={formatUtcTime(item.created_at)}
                          >
                            {formatLocalClock(item.created_at)}
                          </time>
                        </div>
                        <span className="event-preview" title={item.preview}>
                          {item.preview}
                        </span>
                        {item.state === 'failed' ? (
                          <div className="session-row-meta" style={{ marginTop: 'var(--space-2xs)' }}>
                            <span
                              className="field-hint"
                              style={{ color: 'var(--color-error)' }}
                              title={item.failure_reason ?? 'Failed Distillation Batch'}
                            >
                              Blocking failure:{' '}
                              {item.failure_reason ?? 'Automatic retries exhausted'}
                            </span>
                            <div className="tag-row">
                              <button
                                type="button"
                                className="btn-subtle"
                                disabled={failedActionId === item.session_id}
                                onClick={() => void handleRetryFailedBatch(item.session_id)}
                              >
                                {failedActionId === item.session_id ? 'Working...' : 'Retry'}
                              </button>
                              <button
                                type="button"
                                className="btn-subtle"
                                style={{ color: 'var(--color-error)' }}
                                disabled={failedActionId === item.session_id}
                                onClick={() => void handleDiscardFailedBatch(item.session_id)}
                              >
                                Discard
                              </button>
                            </div>
                          </div>
                        ) : null}
                      </li>
                    );
                  })}
                </ul>
              )}

              {tailTotal > 0 ? (
                <div className="pagination-bar">
                  <span className="pagination-meta measure">
                    Showing {rawEvents.length.toLocaleString()} of {tailTotal.toLocaleString()}
                  </span>
                  {tailNextCursor ? (
                    <button
                      type="button"
                      className="btn-subtle page-btn"
                      disabled={tailLoadingMore}
                      onClick={() => void loadOlderTail()}
                    >
                      {tailLoadingMore ? 'Loading...' : 'Load older'}
                    </button>
                  ) : null}
                </div>
              ) : null}
            </section>
          </aside>
        ) : null}
      </div>

      <MemoryInspectorDrawer
        memoryId={selectedMemoryId}
        onClose={() => setSelectedMemoryId(null)}
        onSelectMemory={(id) => setSelectedMemoryId(id)}
        onFilterTag={(t) => {
          setSelectedMemoryId(null);
          onNavigate('memories', { tag: t });
        }}
        onFilterFile={(f) => {
          setSelectedMemoryId(null);
          onNavigate('memories', { file: f });
        }}
        onMutated={async () => {
          await Promise.all([onRefresh(), loadMemories()]);
        }}
      />

      <ModalDialog
        open={saveOpen}
        title="Save shared memory"
        onClose={() => setSaveOpen(false)}
        footer={
          <>
            <button type="button" className="btn" onClick={() => setSaveOpen(false)}>
              Cancel
            </button>
            <button
              type="submit"
              form="save-memory-form"
              className="btn btn-primary"
              disabled={saving}
              aria-busy={saving}
            >
              {saving ? 'Saving...' : 'Save memory'}
            </button>
          </>
        }
      >
        <form id="save-memory-form" className="stack" onSubmit={handleSave}>
          {saveError ? <div className="callout danger">{saveError}</div> : null}
          <div className="grid-2">
            <div className="field">
              <label htmlFor="sm-scope">Scope</label>
              <RimSelect
                id="sm-scope"
                ariaLabel="Memory scope"
                fullWidth
                value={effectiveScope}
                options={availableScopeOptions}
                onChange={(v) => setScope(v as 'project' | 'global')}
              />
              {projects.length === 0 ? (
                <span className="field-hint">
                  No local projects registered yet — saving as Global memory.
                </span>
              ) : null}
            </div>
            <div className="field">
              <label htmlFor="sm-type">Type</label>
              <RimSelect
                id="sm-type"
                ariaLabel="Memory type"
                fullWidth
                value={memType}
                options={TYPE_OPTIONS}
                onChange={setMemType}
              />
            </div>
          </div>

          {effectiveScope === 'project' && projectTargetOptions.length > 0 ? (
            <div className="field">
              <label htmlFor="sm-project">Project</label>
              <RimSelect
                id="sm-project"
                ariaLabel="Target project"
                fullWidth
                value={targetProject || projectFilter || defaultTargetProject}
                options={projectTargetOptions}
                onChange={setTargetProject}
              />
            </div>
          ) : null}

          <div className="field">
            <label htmlFor="sm-title">Title</label>
            <input
              id="sm-title"
              className="input"
              required
              placeholder="Auth tokens use httpOnly cookies"
              value={title}
              onChange={(e) => setTitle(e.target.value)}
            />
          </div>
          <div className="field">
            <label htmlFor="sm-summary">One-line summary (shown in SessionStart briefing)</label>
            <input
              id="sm-summary"
              className="input"
              required
              placeholder="Short durable takeaway for progressive disclosure"
              value={summaryText}
              onChange={(e) => setSummaryText(e.target.value)}
            />
          </div>
          <div className="field">
            <label htmlFor="sm-content">Full details (loaded on demand via memory_get)</label>
            <textarea
              id="sm-content"
              className="textarea"
              rows={5}
              required
              placeholder="Rationale, files touched, edge cases"
              value={content}
              onChange={(e) => setContent(e.target.value)}
            />
          </div>
        </form>
      </ModalDialog>

      <ModalDialog
        open={Boolean(pendingPauseProject)}
        title="Pause capture for this project?"
        onClose={() => {
          if (!privacyBusy) setPendingPauseProject(null);
        }}
        preventClose={privacyBusy}
        footer={
          <>
            <button
              ref={cancelPauseRef}
              type="button"
              className="btn"
              disabled={privacyBusy}
              onClick={() => setPendingPauseProject(null)}
            >
              Cancel
            </button>
            <button
              type="button"
              className="btn btn-danger"
              disabled={privacyBusy}
              aria-busy={privacyBusy}
              onClick={() => {
                if (pendingPauseProject) void applyPrivacyChange(pendingPauseProject, 'paused');
              }}
            >
              {privacyBusy ? 'Pausing...' : 'Pause project'}
            </button>
          </>
        }
      >
        <p>
          Stopping capture for <strong>{pendingPauseProject?.name}</strong> ignores new prompts,
          tool activity, distillation, and Handoff for this project until you switch privacy back
          to Full or Local-only.
        </p>
      </ModalDialog>
    </div>
  );
}
