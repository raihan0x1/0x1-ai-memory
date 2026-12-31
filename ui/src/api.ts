import type {
  AutoStartStatus,
  BackupRunResult,
  BackupsResponse,
  ClientConnection,
  ConnectionPreview,
  ConnectionTestResult,
  ContextPreviewResponse,
  DaemonInfo,
  GeneratedAgeKey,
  ImportReport,
  MemoryContextResponse,
  MemoryDetail,
  MemoryGraphResponse,
  MemoryHit,
  Project,
  ProviderBalanceView,
  RawEventView,
  ReviewReport,
  SessionSummary,
  SettingsView,
  SyncRunReport,
  SyncStatusResponse,
  UniversalMcpSnippets,
  UpdateStatusResponse,
  UsageEntry,
  UsageSummary,
  VaultVerifyReport,
} from './types';

export const DEFAULT_DAEMON_PORT = 10101;

function resolveSameOriginApiUrl(path: string): string {
  if ((!path.startsWith('/api/') && path !== '/health') || path.startsWith('//') || path.includes('\\')) {
    throw new Error(`Refusing non-API request path: ${path}`);
  }
  let url: URL;
  try {
    url = new URL(path, window.location.origin);
  } catch {
    throw new Error(`Malformed API request path: ${path}`);
  }
  if (url.origin !== window.location.origin) {
    throw new Error(`Refusing cross-origin request: ${url.origin}`);
  }
  return `${url.pathname}${url.search}`;
}

export function formatUsd(
  value: number | null | undefined,
  decimals?: number,
  currency = 'USD',
): string {
  const num = typeof value === 'number' && Number.isFinite(value) ? value : 0;
  const prefix = currency === 'USD' ? '$' : `${currency} `;
  const dp = decimals ?? (Math.abs(num) >= 1 ? 2 : 4);
  return `${prefix}${num.toFixed(dp)}`;
}

async function req<T>(path: string, init?: RequestInit): Promise<T> {
  const target = resolveSameOriginApiUrl(path);
  const res = await fetch(target, {
    ...init,
    headers: {
      'Content-Type': 'application/json',
      ...(init?.headers ?? {}),
    },
  });
  if (!res.ok) {
    const text = await res.text();
    throw new Error(text || `HTTP ${res.status}`);
  }
  return res.json() as Promise<T>;
}

function buildQuery(params: Record<string, string | number | boolean | undefined>): string {
  const qs = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) {
    if (v !== undefined && v !== '') qs.set(k, String(v));
  }
  const s = qs.toString();
  return s ? `?${s}` : '';
}

export const api = {
  summary: () => req<UsageSummary>('/api/summary'),
  projects: () => req<{ projects: Project[] }>('/api/projects'),
  setProjectPrivacy: (id: string, privacy_mode: string) =>
    req<{ updated: boolean }>(`/api/projects/${encodeURIComponent(id)}/privacy`, {
      method: 'PATCH',
      body: JSON.stringify({ privacy_mode }),
    }),
  sessions: (
    params: {
      project_id?: string;
      client?: string;
      hide_empty?: boolean;
      limit?: number;
      offset?: number;
    } = {},
    signal?: AbortSignal,
  ) =>
    req<{ sessions: SessionSummary[]; total: number; limit: number; offset: number }>(
      `/api/sessions${buildQuery(params)}`,
      { signal },
    ),
  distillSession: (id: string) =>
    req<{ queued: boolean; session_id: string }>(
      `/api/sessions/${encodeURIComponent(id)}/distill`,
      { method: 'POST' },
    ),
  retrySessionFailed: (id: string) =>
    req<{ retried: boolean; session_id: string; events: number; reason?: string }>(
      `/api/sessions/${encodeURIComponent(id)}/retry`,
      { method: 'POST' },
    ),
  discardSessionFailed: (id: string) =>
    req<{ discarded: boolean; session_id: string; events: number; reason?: string }>(
      `/api/sessions/${encodeURIComponent(id)}/discard`,
      { method: 'POST' },
    ),
  distillFlush: () =>
    req<{ queued_sessions: number; session_ids: string[] }>('/api/distill/flush', {
      method: 'POST',
    }),
  rawEvents: (
    params: { project_id?: string; client?: string; kind?: string; limit?: number; before?: string } = {},
    signal?: AbortSignal,
  ) =>
    req<{ events: RawEventView[]; total: number; limit: number; next_cursor: string | null }>(
      `/api/raw-events${buildQuery(params)}`,
      { signal },
    ),
  searchMemories: (params: Record<string, string | number | boolean | undefined>, signal?: AbortSignal) =>
    req<{ count: number; total: number; limit: number; offset: number; memories: MemoryHit[] }>(
      `/api/memories${buildQuery(params)}`,
      { signal },
    ),
  memoryContext: (id: string) =>
    req<MemoryContextResponse>(`/api/memories/${encodeURIComponent(id)}/context`),
  graph: (params: Record<string, string | number | boolean | undefined>, signal?: AbortSignal) =>
    req<MemoryGraphResponse>(`/api/graph${buildQuery(params)}`, { signal }),
  review: (projectId?: string, signal?: AbortSignal) =>
    req<ReviewReport>(`/api/review${buildQuery(projectId ? { project_id: projectId } : {})}`, {
      signal,
    }),
  dismissReviewItem: (fingerprint: string, projectId: string) =>
    req<{ dismissed: boolean; fingerprint: string }>('/api/review/dismiss', {
      method: 'POST',
      body: JSON.stringify({ fingerprint, project_id: projectId }),
    }),
  restoreReviewItem: (fingerprint: string) =>
    req<{ restored: boolean; fingerprint: string }>(
      `/api/review/dismiss/${encodeURIComponent(fingerprint)}`,
      { method: 'DELETE' },
    ),
  clearReviewDismissals: (projectId?: string) =>
    req<{ cleared: number }>(
      `/api/review/dismiss${buildQuery(projectId ? { project_id: projectId } : {})}`,
      { method: 'DELETE' },
    ),
  createMemory: (body: {
    scope: string;
    project_id?: string | null;
    memory_type: string;
    title: string;
    summary: string;
    content: string;
    tags?: string[];
    files?: string[];
    status?: string;
  }) =>
    req<{ memory: MemoryDetail }>('/api/memories', {
      method: 'POST',
      body: JSON.stringify(body),
    }),
  updateMemory: (
    id: string,
    patch: Partial<{
      status: string;
      title: string;
      summary: string;
      content: string;
      tags: string[];
      files: string[];
      superseded_by: string;
      dismiss_correction_by: string;
    }>,
  ) =>
    req<{ memory: MemoryDetail }>(`/api/memories/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      body: JSON.stringify(patch),
    }),
  deleteMemory: (id: string) =>
    req<{ deleted: boolean }>(`/api/memories/${encodeURIComponent(id)}`, { method: 'DELETE' }),
  contextPreview: (projectId?: string) => {
    const qs = projectId ? `?project_id=${encodeURIComponent(projectId)}` : '';
    return req<ContextPreviewResponse>(`/api/context-preview${qs}`);
  },
  usageHistory: (params: { limit?: number; offset?: number } = {}) =>
    req<{ usage: UsageEntry[]; total: number; limit: number; offset: number }>(
      `/api/usage${buildQuery(params)}`,
    ),
  providerBalance: (refresh = false) =>
    req<ProviderBalanceView>(
      `/api/usage/provider-balance${buildQuery(refresh ? { refresh: true } : {})}`,
    ),
  settings: () => req<SettingsView>('/api/settings'),
  patchSettings: (patch: Record<string, unknown>) =>
    req<SettingsView>('/api/settings', {
      method: 'PATCH',
      body: JSON.stringify(patch),
    }),
  testEngine: (draft?: Record<string, unknown>) =>
    req<ConnectionTestResult>('/api/engine/test', {
      method: 'POST',
      ...(draft ? { body: JSON.stringify(draft) } : {}),
    }),
  connections: () => req<{ connections: ClientConnection[] }>('/api/connections'),
  universalSnippets: () => req<UniversalMcpSnippets>('/api/connections/universal'),
  previewConnect: (client: string) =>
    req<ConnectionPreview>(`/api/connections/${encodeURIComponent(client)}/preview`),
  connectClient: (client: string) =>
    req<{ connection: ClientConnection }>(`/api/connections/${encodeURIComponent(client)}/connect`, {
      method: 'POST',
    }),
  disconnectClient: (client: string) =>
    req<{ connection: ClientConnection }>(
      `/api/connections/${encodeURIComponent(client)}/disconnect`,
      { method: 'POST' },
    ),
  pingClient: (client: string) =>
    req<{
      ok: boolean;
      mcp_ok: boolean;
      config_connected: boolean;
      mcp_url: string;
      connection: ClientConnection | null;
    }>(`/api/connections/${encodeURIComponent(client)}/ping`, { method: 'POST' }),
  daemon: () => req<DaemonInfo>('/api/daemon'),
  stopDaemon: () => req<{ stopping: boolean }>('/api/daemon/stop', { method: 'POST' }),
  setAutostart: (enabled: boolean) =>
    req<AutoStartStatus>('/api/daemon/autostart', {
      method: 'POST',
      body: JSON.stringify({ enabled }),
    }),
  health: () => req<{ ok: boolean; service: string; version: string }>('/health'),
  updateStatus: () => req<UpdateStatusResponse>('/api/updates/status'),
  checkUpdates: () => req<UpdateStatusResponse>('/api/updates/check', { method: 'POST' }),
  applyUpdate: () => req<UpdateStatusResponse>('/api/updates/apply', { method: 'POST' }),
  dismissUpdate: (version: string) =>
    req<UpdateStatusResponse>('/api/updates/dismiss', {
      method: 'POST',
      body: JSON.stringify({ version }),
    }),
  ackWhatsNew: () => req<UpdateStatusResponse>('/api/updates/ack-whats-new', { method: 'POST' }),
  fetchWhatsNew: () => req<UpdateStatusResponse>('/api/updates/fetch-whats-new', { method: 'POST' }),
  backups: () => req<BackupsResponse>('/api/backups'),
  createBackup: (body?: { keep?: number; kind?: string }) =>
    req<BackupRunResult>('/api/backups', {
      method: 'POST',
      ...(body ? { body: JSON.stringify(body) } : {}),
    }),
  downloadExport: async (params: {
    project_id?: string;
    format?: 'json' | 'jsonl';
    include_recall_stats?: boolean;
    include_tombstones?: boolean;
    include_local_only?: boolean;
  }): Promise<{ filename: string; blob: Blob }> => {
    const target = resolveSameOriginApiUrl(`/api/export${buildQuery(params)}`);
    const res = await fetch(target);
    if (!res.ok) {
      const text = await res.text();
      throw new Error(text || `HTTP ${res.status}`);
    }
    const cd = res.headers.get('content-disposition') ?? '';
    const match = cd.match(/filename="([^"]+)"/);
    const filename =
      match?.[1] ??
      (params.format === 'jsonl' ? '0x1-memory-export.jsonl' : '0x1-memory-export.json');
    return { filename, blob: await res.blob() };
  },
  importBundle: (body: {
    payload: string;
    dry_run?: boolean;
    no_backup?: boolean;
    remap_projects?: Record<string, string>;
  }) =>
    req<ImportReport>('/api/import', {
      method: 'POST',
      body: JSON.stringify(body),
    }),
  syncStatus: () => req<SyncStatusResponse>('/api/sync/status'),
  saveSyncConfig: (patch: {
    enabled?: boolean;
    vault_dir?: string;
    remote_url?: string;
    branch?: string;
    include_recall_stats?: boolean;
    encryption_enabled?: boolean;
    encryption_key_path?: string;
  }) =>
    req<SyncStatusResponse>('/api/sync/config', {
      method: 'POST',
      body: JSON.stringify(patch),
    }),
  runSync: (body?: {
    pull?: boolean;
    push?: boolean;
    dry_run?: boolean;
    remap_projects?: Record<string, string>;
  }) =>
    req<SyncRunReport>('/api/sync/run', {
      method: 'POST',
      ...(body ? { body: JSON.stringify(body) } : {}),
    }),
  verifySync: () => req<VaultVerifyReport>('/api/sync/verify', { method: 'POST' }),
  generateSyncKey: (body?: { force?: boolean; key_path?: string }) =>
    req<GeneratedAgeKey>('/api/sync/key/generate', {
      method: 'POST',
      ...(body ? { body: JSON.stringify(body) } : {}),
    }),
  importSyncKey: (body: { secret_key: string; key_path?: string }) =>
    req<{ key_path: string; public_key: string }>('/api/sync/key/import', {
      method: 'POST',
      body: JSON.stringify(body),
    }),
};

function parseUtcDate(iso: string): Date | null {
  const trimmed = iso.trim();
  const hasZone = /([zZ]|[+-]\d{2}:?\d{2})$/.test(trimmed);
  const normalized = hasZone ? trimmed : `${trimmed.replace(' ', 'T')}Z`;
  const d = new Date(normalized);
  return Number.isNaN(d.getTime()) ? null : d;
}

/** Exact UTC timestamp for tooltip details alongside local timestamps. */
export function formatUtcTime(iso: string | null | undefined): string {
  if (!iso) return 'none';
  const d = parseUtcDate(iso);
  if (!d) return iso;
  const yyyy = d.getUTCFullYear();
  const mm = String(d.getUTCMonth() + 1).padStart(2, '0');
  const dd = String(d.getUTCDate()).padStart(2, '0');
  const hh = String(d.getUTCHours()).padStart(2, '0');
  const mi = String(d.getUTCMinutes()).padStart(2, '0');
  const ss = String(d.getUTCSeconds()).padStart(2, '0');
  return `${yyyy}-${mm}-${dd} ${hh}:${mi}:${ss} UTC`;
}

function localDayKey(d: Date): string {
  const yyyy = d.getFullYear();
  const mm = String(d.getMonth() + 1).padStart(2, '0');
  const dd = String(d.getDate()).padStart(2, '0');
  return `${yyyy}-${mm}-${dd}`;
}

/** Local timestamp (`YYYY-MM-DD HH:MM:SS`). */
export function formatLocalTime(iso: string | null | undefined): string {
  if (!iso) return 'none';
  const d = parseUtcDate(iso);
  if (!d) return iso;
  const hh = String(d.getHours()).padStart(2, '0');
  const mi = String(d.getMinutes()).padStart(2, '0');
  const ss = String(d.getSeconds()).padStart(2, '0');
  return `${localDayKey(d)} ${hh}:${mi}:${ss}`;
}

/** Short local `HH:MM:SS` clock for compact live stream tails and session rows. */
export function formatLocalClock(iso: string | null | undefined): string {
  if (!iso) return '--:--:--';
  const d = parseUtcDate(iso);
  if (!d) return iso;
  const hh = String(d.getHours()).padStart(2, '0');
  const mi = String(d.getMinutes()).padStart(2, '0');
  const ss = String(d.getSeconds()).padStart(2, '0');
  return `${hh}:${mi}:${ss}`;
}

/** Local calendar day label (`Today · YYYY-MM-DD`, `Yesterday · YYYY-MM-DD`, or `YYYY-MM-DD`). */
export function formatLocalDayLabel(iso: string): string {
  const d = parseUtcDate(iso);
  if (!d) return 'Unknown date';
  const key = localDayKey(d);
  const now = new Date();
  const todayKey = localDayKey(now);
  const yest = new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1);
  const yestKey = localDayKey(yest);
  if (key === todayKey) return `Today · ${key}`;
  if (key === yestKey) return `Yesterday · ${key}`;
  return key;
}

export function formatLocalDayKey(iso: string): string {
  const d = parseUtcDate(iso);
  return d ? localDayKey(d) : 'unknown';
}

export function formatPlatformName(platform?: string | null): string {
  switch (platform?.trim().toLowerCase()) {
    case 'macos':
      return 'macOS';
    case 'linux':
      return 'Linux';
    case 'windows':
      return 'Windows';
    default:
      return platform?.trim() || 'local';
  }
}
