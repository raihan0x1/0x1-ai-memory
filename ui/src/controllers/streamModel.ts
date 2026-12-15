import type {
  ClientConnection,
  MemoryHit,
  Project,
  RawEventView,
  SessionSummary,
  UsageSummary,
} from '../types';

export const MEM_PAGE_SIZE = 10;
export const SESSIONS_PAGE_SIZE = 6;
export const TAIL_PAGE_SIZE = 20;
export const TICK_DEBOUNCE_MS = 300;

export type StreamGroupMode = 'day' | 'session' | 'flat';
export type TailFilter = 'signal' | 'distill' | 'recall' | 'all';

export const EVENT_LABELS: Record<string, string> = {
  prompt: 'Prompt',
  turn_stop: 'Turn End',
  tool_error: 'Tool Error',
  tool_use: 'Tool',
  distill_result: 'Distill',
  recall: 'Recall',
  cache_drop: 'Cache Drop',
  model_switch: 'Model Switch',
};

export const HOST_LABELS: Record<string, string> = {
  't3-code': 'T3 Code',
  orca: 'Orca',
  terminal: 'terminal',
};

export function viaHost(host: string | null): string {
  return host ? ` via ${HOST_LABELS[host] ?? host}` : '';
}

const DEFERRED_REASON_LABELS: Record<string, string> = {
  no_provider: 'No provider configured',
  budget_exhausted: 'Daily budget reached',
  local_only: 'Local-only project',
  paused: 'Project paused',
};

export function deferredReasonLabel(reason: string | null | undefined): string {
  return reason ? (DEFERRED_REASON_LABELS[reason] ?? reason) : 'Waiting for the condition to clear';
}

export const PRIVACY_OPTIONS = [
  { value: 'full', label: 'Full', meta: 'distill' },
  { value: 'local_only', label: 'Local-only', meta: 'no API' },
  { value: 'paused', label: 'Paused', meta: 'off' },
];

export const SCOPE_OPTIONS = [
  { value: 'project', label: 'Project (shared across all AI clients)' },
  { value: 'global', label: 'Global (personal preference across repos)' },
];

export const TYPE_OPTIONS = [
  { value: 'decision', label: 'decision' },
  { value: 'architecture', label: 'architecture' },
  { value: 'bugfix', label: 'bugfix' },
  { value: 'preference', label: 'preference' },
  { value: 'pattern', label: 'pattern' },
  { value: 'session_summary', label: 'session_summary' },
];

export interface AggregatedTailRow {
  key: string;
  item: RawEventView;
  repeatCount: number;
}

export function aggregateTail(items: RawEventView[]): AggregatedTailRow[] {
  const out: AggregatedTailRow[] = [];
  for (const item of items) {
    const canAggregate =
      (item.event_type === 'tool_use' || item.event_type === 'tool_error') &&
      Boolean(item.tool_name) &&
      item.state !== 'failed';
    const prev = out[out.length - 1];
    if (
      canAggregate &&
      prev &&
      prev.item.state === item.state &&
      prev.item.session_id === item.session_id &&
      prev.item.event_type === item.event_type &&
      prev.item.tool_name === item.tool_name
    ) {
      prev.repeatCount += 1;
    } else {
      out.push({ key: item.id, item, repeatCount: 1 });
    }
  }
  return out;
}

export function mergeOlderTail(prev: RawEventView[], incoming: RawEventView[]): RawEventView[] {
  const seen = new Set(prev.map((ev) => ev.id));
  const older = incoming.filter((ev) => !seen.has(ev.id));
  return [...prev, ...older];
}

export interface BudgetMeterState {
  tokenPct: number;
  costPct: number;
  budgetPct: number;
  hasDailyLimit: boolean;
  meterClass: '' | 'warn' | 'danger';
}

export function computeBudgetMeter(summary: UsageSummary | null): BudgetMeterState {
  const tokenPct =
    summary && summary.daily_token_cap > 0
      ? Math.min(100, Math.round((summary.today_total_tokens / summary.daily_token_cap) * 100))
      : 0;
  const costPct =
    summary && summary.daily_cost_cap_usd > 0
      ? Math.min(100, Math.round((summary.today_cost_usd / summary.daily_cost_cap_usd) * 100))
      : 0;
  const budgetPct = Math.max(tokenPct, costPct);
  const hasDailyLimit = Boolean(
    summary && (summary.daily_token_cap > 0 || summary.daily_cost_cap_usd > 0),
  );
  const meterClass = budgetPct >= 90 ? 'danger' : budgetPct >= 70 ? 'warn' : '';
  return { tokenPct, costPct, budgetPct, hasDailyLimit, meterClass };
}

export function pickDefaultTargetProject(projects: Project[]): string {
  return projects.find((p) => p.name !== 'unknown-project')?.id ?? projects[0]?.id ?? '';
}

export function buildClientFilterOptions(
  connections: ClientConnection[],
): Array<{ value: string; label: string }> {
  const active = connections.filter(
    (c) => c.connected || c.detected || Boolean(c.last_event_at || c.last_heartbeat_at),
  );
  const list = active.length > 0 ? active : connections;
  return [
    { value: '', label: 'All AI clients' },
    ...list.map((c) => ({ value: c.client_id, label: c.display_name })),
  ];
}

export interface MemoryGroup {
  key: string;
  label: string;
  items: MemoryHit[];
}

export interface StreamTimeFormatters {
  dayKey: (iso: string) => string;
  dayLabel: (iso: string) => string;
  clock: (iso: string) => string;
}

export function groupMemories(
  items: MemoryHit[],
  groupMode: StreamGroupMode,
  sessionMap: Map<string, SessionSummary>,
  fmt: StreamTimeFormatters,
): MemoryGroup[] {
  if (groupMode === 'flat') {
    return [{ key: 'all', label: `All recent (${items.length})`, items }];
  }
  const groups = new Map<string, { label: string; items: MemoryHit[] }>();
  for (const m of items) {
    let key: string;
    let label: string;
    if (groupMode === 'day') {
      key = fmt.dayKey(m.updated_at);
      label = fmt.dayLabel(m.updated_at);
    } else {
      key = m.session_id || `manual_${m.source_client}`;
      const sess = m.session_id ? sessionMap.get(m.session_id) : undefined;
      label = sess
        ? `${sess.source_client}${viaHost(sess.host)} · ${sess.project_name ?? 'project'}${sess.branch ? ` (${sess.branch})` : ''} · started ${fmt.clock(sess.started_at)}`
        : m.session_id
          ? `${m.source_client} · session ${m.session_id.slice(0, 12)}`
          : `Manual / MCP (${m.source_client})`;
    }
    const existing = groups.get(key);
    if (existing) existing.items.push(m);
    else groups.set(key, { label, items: [m] });
  }
  return Array.from(groups.entries()).map(([key, g]) => ({ key, ...g }));
}
