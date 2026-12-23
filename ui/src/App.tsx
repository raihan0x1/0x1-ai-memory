import { Suspense, lazy, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { api, DEFAULT_DAEMON_PORT } from './api';
import { CommandPalette, type CommandAction } from './components/CommandPalette';
import { GlobalTooltip } from './components/GlobalTooltip';
import {
  IconClose,
  IconEngine,
  IconMemory,
  IconMoon,
  IconPlug,
  IconStream,
  IconSun,
} from './components/Icons';
import { UpdateModal, WhatsNewModal } from './components/UpdateModals';
import { StreamPage } from './pages/StreamPage';

const ConnectionsPage = lazy(() =>
  import('./pages/ConnectionsPage').then((m) => ({ default: m.ConnectionsPage })),
);
const EnginePage = lazy(() =>
  import('./pages/EnginePage').then((m) => ({ default: m.EnginePage })),
);
const MemoriesPage = lazy(() =>
  import('./pages/MemoriesPage').then((m) => ({ default: m.MemoriesPage })),
);
const OnboardingPage = lazy(() =>
  import('./pages/OnboardingPage').then((m) => ({ default: m.OnboardingPage })),
);

function TabFallback({ label }: { label: string }) {
  return (
    <section className="panel" aria-busy="true" aria-label={label}>
      <div className="panel-body">
        <div className="skeleton-row">
          <div className="skeleton-bar skeleton-bar--short" />
          <div className="skeleton-bar skeleton-bar--wide" />
        </div>
      </div>
    </section>
  );
}
import type {
  ClientConnection,
  DaemonInfo,
  Project,
  SettingsView,
  UpdateStatusResponse,
  UsageSummary,
} from './types';

// Keep in sync with the SPA route list in static_ui_handler (src/server.rs), or refresh on a new tab 404s.
export type Tab ='stream' | 'memories' | 'connections' | 'engine' | 'onboarding';

const UPDATE_PROMPTED_STORAGE_KEY = 'ox1_update_prompted_version';
const COLOR_SCHEME_STORAGE_KEY = 'color-scheme';

type ColorSchemeMode = 'light' | 'dark';

function readStoredColorScheme(): ColorSchemeMode | null {
  try {
    const v = window.localStorage.getItem(COLOR_SCHEME_STORAGE_KEY);
    return v === 'light' || v === 'dark' ? v : null;
  } catch {
    return null;
  }
}

function applyColorSchemeMeta(stored: ColorSchemeMode | null) {
  const meta = document.querySelector('meta[name="color-scheme"]');
  if (meta) {
    meta.setAttribute('content', stored ?? 'light dark');
  }
}

function useColorScheme() {
  const [stored, setStored] = useState<ColorSchemeMode | null>(readStoredColorScheme);
  const [systemDark, setSystemDark] = useState<boolean>(() =>
    typeof window !== 'undefined' && typeof window.matchMedia === 'function'
      ? window.matchMedia('(prefers-color-scheme: dark)').matches
      : true,
  );

  useEffect(() => {
    applyColorSchemeMeta(stored);
  }, [stored]);

  useEffect(() => {
    if (typeof window.matchMedia !== 'function') return;
    const mq = window.matchMedia('(prefers-color-scheme: dark)');
    const onSystemChange = (e: MediaQueryListEvent) => setSystemDark(e.matches);
    const onStorage = (e: StorageEvent) => {
      if (e.key === COLOR_SCHEME_STORAGE_KEY) {
        setStored(readStoredColorScheme());
      }
    };
    mq.addEventListener('change', onSystemChange);
    window.addEventListener('storage', onStorage);
    return () => {
      mq.removeEventListener('change', onSystemChange);
      window.removeEventListener('storage', onStorage);
    };
  }, []);

  const effective: ColorSchemeMode = stored ?? (systemDark ? 'dark' : 'light');

  const toggle = useCallback(() => {
    const systemMode: ColorSchemeMode = systemDark ? 'dark' : 'light';
    const target: ColorSchemeMode = effective === 'dark' ? 'light' : 'dark';
    const nextStored: ColorSchemeMode | null = target === systemMode ? null : target;
    document.documentElement.classList.add('theme-switching');
    try {
      if (nextStored === null) {
        window.localStorage.removeItem(COLOR_SCHEME_STORAGE_KEY);
      } else {
        window.localStorage.setItem(COLOR_SCHEME_STORAGE_KEY, nextStored);
      }
    } catch {
      // Still update meta/state when storage is restricted
    }
    setStored(nextStored);
    applyColorSchemeMeta(nextStored);
    void document.body.offsetHeight;
    window.requestAnimationFrame(() =>
      window.requestAnimationFrame(() => {
        document.documentElement.classList.remove('theme-switching');
      }),
    );
  }, [effective, systemDark]);

  return { effective, toggle };
}

const TAB_TITLES: Record<Tab, string> = {
  stream: 'Live Stream | AI Memory',
  memories: 'Memories | AI Memory',
  connections: 'Connections | AI Memory',
  engine: 'Engine & Budget | AI Memory',
  onboarding: 'Onboarding | AI Memory',
};

const ROUTE_TABS = new Set<Tab>(['memories', 'connections', 'engine', 'onboarding']);

function readTabFromUrl(): Tab {
  const path = window.location.pathname.replace(/^\/+|\/+$/g, '') as Tab;
  if (ROUTE_TABS.has(path)) return path;
  const param = new URLSearchParams(window.location.search).get('tab') as Tab | null;
  if (param && ROUTE_TABS.has(param)) return param;
  return 'stream';
}

export function App() {
  const { effective: colorScheme, toggle: toggleColorScheme } = useColorScheme();
  const [tab, setTabState] = useState<Tab>(readTabFromUrl);
  const [engineVisited, setEngineVisited] = useState(tab === 'engine');
  const [summary, setSummary] = useState<UsageSummary | null>(null);
  const [projects, setProjects] = useState<Project[]>([]);
  const [connections, setConnections] = useState<ClientConnection[]>([]);
  const [settings, setSettings] = useState<SettingsView | null>(null);
  const [daemon, setDaemon] = useState<DaemonInfo | null>(null);
  const [updateStatus, setUpdateStatus] = useState<UpdateStatusResponse | null>(null);
  const [sseMemoryTick, setSseMemoryTick] = useState(0);
  const [sseSessionTick, setSseSessionTick] = useState(0);
  const [sseTailTick, setSseTailTick] = useState(0);
  const [sseUsageTick, setSseUsageTick] = useState(0);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [sseConnected, setSseConnected] = useState(false);
  const [daemonStopped, setDaemonStopped] = useState(false);
  const [checkedOnboardingRedirect, setCheckedOnboardingRedirect] = useState(false);
  const [updateModalOpen, setUpdateModalOpen] = useState(false);
  const [updateModalAuto, setUpdateModalAuto] = useState(false);
  const [whatsNewOpen, setWhatsNewOpen] = useState(false);
  const [whatsNewAuto, setWhatsNewAuto] = useState(false);
  const [cmdOpen, setCmdOpen] = useState(false);

  const whatsNewAutoHandledRef = useRef(false);
  const updateAutoPromptedRef = useRef<string | null>(null);
  const updateModalOpenRef = useRef(updateModalOpen);
  updateModalOpenRef.current = updateModalOpen;

  const setTab = useCallback(
    (next: Tab, replace = false, queryParams?: Record<string, string>) => {
      if (!replace && !queryParams) {
        const currentUrl = new URL(window.location.href);
        const currentPathTab = currentUrl.pathname.replace(/^\/+|\/+$/g, '') || 'stream';
        if (currentPathTab === next && !currentUrl.search) {
          setTabState(next);
          return;
        }
      }
      setTabState(next);
      const url = new URL(window.location.href);
      url.pathname = next === 'stream' ? '/' : `/${next}`;
      url.search = '';
      if (queryParams) {
        for (const [k, v] of Object.entries(queryParams)) {
          if (v) url.searchParams.set(k, v);
        }
      }
      if (replace) {
        window.history.replaceState({}, '', url);
      } else {
        window.history.pushState({}, '', url);
      }
    },
    [],
  );

  useEffect(() => {
    const onPop = () => setTabState(readTabFromUrl());
    window.addEventListener('popstate', onPop);
    return () => window.removeEventListener('popstate', onPop);
  }, []);

  useEffect(() => {
    if (tab === 'engine') setEngineVisited(true);
    if (tab !== 'onboarding') {
      document.title = TAB_TITLES[tab];
    }
  }, [tab]);

  const refresh = useCallback(async () => {
    try {
      const [sum, proj, cfg, dm, conns, upd] = await Promise.all([
        api.summary(),
        api.projects(),
        api.settings(),
        api.daemon(),
        api.connections(),
        api.updateStatus().catch(() => null),
      ]);
      setSummary(sum);
      setProjects(proj.projects);
      setSettings(cfg);
      setDaemon(dm);
      setConnections(conns.connections);
      if (upd) setUpdateStatus(upd);
      setError(null);
      setDaemonStopped(false);
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Failed to load daemon data');
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (!checkedOnboardingRedirect && settings) {
      setCheckedOnboardingRedirect(true);
      if (!settings.onboarding_completed && tab !== 'onboarding') {
        setTab('onboarding', true);
      }
    }
  }, [checkedOnboardingRedirect, settings, tab, setTab]);

  useEffect(() => {
    if (
      tab !== 'onboarding' &&
      !whatsNewAutoHandledRef.current &&
      updateStatus?.whats_new.should_show
    ) {
      whatsNewAutoHandledRef.current = true;
      setWhatsNewAuto(true);
      setWhatsNewOpen(true);
    }
  }, [tab, updateStatus]);

  useEffect(() => {
    if (tab === 'onboarding' || whatsNewOpen || updateStatus?.whats_new.should_show) {
      return;
    }
    if (!updateStatus?.update_available || !updateStatus.latest_release) {
      return;
    }
    const latestVer = updateStatus.latest_release.version;
    if (updateStatus.dismissed_version === latestVer) {
      return;
    }
    if (updateModalOpenRef.current || updateAutoPromptedRef.current === latestVer) {
      return;
    }
    try {
      if (window.localStorage.getItem(UPDATE_PROMPTED_STORAGE_KEY) === latestVer) {
        updateAutoPromptedRef.current = latestVer;
        return;
      }
      window.localStorage.setItem(UPDATE_PROMPTED_STORAGE_KEY, latestVer);
    } catch {
      // Ignore storage failures in private browsing or restricted contexts
    }
    updateAutoPromptedRef.current = latestVer;
    setUpdateModalAuto(true);
    setUpdateModalOpen(true);
  }, [tab, updateStatus, whatsNewOpen]);

  useEffect(() => {
    void refresh();
    const es = new EventSource('/api/stream');
    const timers = new Map<string, number>();
    let opened = false;
    // Events that arrived while the tab was hidden; one resync replaces them all.
    let stale = false;

    const debounce = (key: string, fn: () => void) => {
      window.clearTimeout(timers.get(key));
      timers.set(key, window.setTimeout(fn, 300));
    };
    const resync = () => {
      if (document.hidden) {
        stale = true;
        return;
      }
      stale = false;
      void refresh();
      setSseMemoryTick((t) => t + 1);
      setSseSessionTick((t) => t + 1);
      setSseTailTick((t) => t + 1);
      setSseUsageTick((t) => t + 1);
    };
    const onVisibility = () => {
      if (stale) resync();
    };
    document.addEventListener('visibilitychange', onVisibility);

    es.onopen = () => {
      setSseConnected(true);
      setDaemonStopped(false);
      // A reconnect means events were missed while the stream was down.
      if (opened) resync();
      opened = true;
    };
    es.onerror = () => setSseConnected(false);

    const kinds = [
      'memory_created',
      'memory_updated',
      'memory_deleted',
      'usage_recorded',
      'connection_changed',
      'raw_event',
    ] as const;
    for (const kind of kinds) {
      es.addEventListener(kind, (ev) => {
        let isDistillResult = false;
        if (kind === 'raw_event' && ev instanceof MessageEvent && typeof ev.data === 'string') {
          try {
            const outer = JSON.parse(ev.data) as { payload?: { event_type?: unknown } };
            isDistillResult = outer.payload?.event_type === 'distill_result';
          } catch {
            // ignore malformed stream payload
          }
        }
        if (document.hidden) {
          stale = true;
          return;
        }
        const memoryKind =
          kind === 'memory_created' || kind === 'memory_updated' || kind === 'memory_deleted';
        if (memoryKind) setSseMemoryTick((t) => t + 1);
        if (kind === 'raw_event' || kind === 'usage_recorded' || kind === 'memory_created') {
          setSseSessionTick((t) => t + 1);
          setSseTailTick((t) => t + 1);
        }
        if (memoryKind || kind === 'usage_recorded' || isDistillResult) {
          setSseUsageTick((t) => t + 1);
          debounce('summary', () => {
            api.summary().then(setSummary, () => undefined);
          });
        }
        if (kind === 'connection_changed') {
          debounce('connections', () => {
            api.connections().then((c) => setConnections(c.connections), () => undefined);
          });
        }
      });
    }

    es.addEventListener('update_status', (ev) => {
      if (ev instanceof MessageEvent && typeof ev.data === 'string') {
        try {
          const outer = JSON.parse(ev.data) as { payload?: UpdateStatusResponse };
          if (outer.payload) setUpdateStatus(outer.payload);
        } catch {
          // ignore malformed update status event
        }
      }
    });

    return () => {
      for (const t of timers.values()) window.clearTimeout(t);
      document.removeEventListener('visibilitychange', onVisibility);
      es.close();
    };
  }, [refresh]);

  const handleCloseWhatsNew = useCallback(async () => {
    setWhatsNewOpen(false);
    if (updateStatus?.whats_new.should_show) {
      try {
        const next = await api.ackWhatsNew();
        setUpdateStatus(next);
      } catch {
        setUpdateStatus((prev) =>
          prev ? { ...prev, whats_new: { ...prev.whats_new, should_show: false } } : prev,
        );
      }
    }
  }, [updateStatus]);

  const handleOpenWhatsNew = useCallback(async () => {
    setWhatsNewAuto(false);
    setWhatsNewOpen(true);
    if (updateStatus && !updateStatus.whats_new.body) {
      try {
        const next = await api.fetchWhatsNew();
        setUpdateStatus(next);
      } catch {
        // Offline fallback handles missing release notes inside the modal
      }
    }
  }, [updateStatus]);

  const handleCheckUpdates = useCallback(async () => {
    const next = await api.checkUpdates();
    setUpdateStatus(next);
  }, []);

  const completeOnboarding = useCallback(async () => {
    try {
      const updated = await api.patchSettings({ onboarding_completed: true });
      setSettings(updated);
    } catch {
      // Even if saving fails transiently, let the user proceed to the dashboard.
    }
    setTab('stream');
    await refresh();
  }, [refresh, setTab]);

  const mismatchedClients = connections.filter((c) => c.port_mismatch);
  const showUpdatePill = Boolean(
    updateStatus?.update_available &&
      updateStatus.latest_release &&
      updateStatus.dismissed_version !== updateStatus.latest_release.version,
  );

  const themeToggleButton = (
    <button
      type="button"
      className="theme-toggle"
      aria-label={colorScheme === 'dark' ? 'Switch to light theme' : 'Switch to dark theme'}
      data-tooltip={colorScheme === 'dark' ? 'Switch to Rim Day (light)' : 'Switch to Rim Night (dark)'}
      onClick={toggleColorScheme}
    >
      {colorScheme === 'dark' ? <IconSun size={13} /> : <IconMoon size={13} />}
      <span>{colorScheme === 'dark' ? 'Light' : 'Dark'}</span>
    </button>
  );

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        setCmdOpen((open) => !open);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  const commandActions = useMemo<CommandAction[]>(
    () => [
      {
        id: 'go-stream',
        label: 'Live cross-agent stream',
        hint: 'G S',
        keywords: 'home activity sessions queue',
        run: () => setTab('stream'),
      },
      {
        id: 'go-graph',
        label: 'Knowledge graph map',
        hint: 'G K',
        keywords: 'memories network canvas bubbles anchors',
        run: () => setTab('memories', false, { view: 'graph' }),
      },
      {
        id: 'go-memories',
        label: 'Memories grouped list',
        hint: 'G M',
        keywords: 'search filter recall',
        run: () => setTab('memories'),
      },
      {
        id: 'go-connections',
        label: 'AI client connections',
        hint: 'G C',
        keywords: 'mcp hooks claude codex antigravity opencode',
        run: () => setTab('connections'),
      },
      {
        id: 'go-engine',
        label: 'Engine & budget settings',
        hint: 'G E',
        keywords: 'usage ledger cost limits backup sync daemon',
        run: () => setTab('engine'),
      },
      {
        id: 'toggle-theme',
        label: colorScheme === 'dark' ? 'Switch to Rim Day (light)' : 'Switch to Rim Night (dark)',
        hint: 'T',
        keywords: 'theme dark light appearance',
        run: toggleColorScheme,
      },
      {
        id: 'refresh-daemon',
        label: 'Refresh live daemon data',
        hint: 'R',
        keywords: 'reload sync summary',
        run: () => void refresh(),
      },
    ],
    [colorScheme, refresh, setTab, toggleColorScheme],
  );

  if (daemonStopped) {
    return (
      <div className="shell">
        <a href="#main-content" className="skip-link visually-hidden">
          Skip to main content
        </a>
        <header className="topbar">
          <div className="topbar-inner">
            <span className="brand">
              <span className="brand-mark">0x1</span>
              <span>AI Memory</span>
            </span>
            <div className="topbar-meta" role="status">
              <span className="telemetry-status">
                <span className="signal-square signal-square--offline" aria-hidden="true" />
                <span>Daemon stopped</span>
              </span>
              <span className="topbar-sep" aria-hidden="true" />
              {themeToggleButton}
            </div>
          </div>
        </header>

        <main id="main-content" tabIndex={-1} className="main">
          <section className="panel stopped-panel">
            <div className="panel-body stack">
              <div>
                <h1 className="page-title">Daemon stopped</h1>
                <p className="page-subtitle">
                  AI Memory shut down cleanly. Local hooks fail open so your coding agents are
                  never blocked.
                </p>
              </div>
              <div className="field">
                <span className="field-label">Start again anytime from your terminal</span>
                <pre className="code-block">
                  {'0x1-memory\n# or\nnpx 0x1-ai-memory'}
                </pre>
              </div>
              <div className="head-actions">
                <button type="button" className="btn btn-primary" onClick={() => void refresh()}>
                  Check connection
                </button>
              </div>
            </div>
          </section>
        </main>
      </div>
    );
  }

  if (tab === 'onboarding') {
    return (
      <div className="shell">
        <a href="#main-content" className="skip-link visually-hidden">
          Skip to main content
        </a>
        <header className="topbar">
          <div className="topbar-inner">
            <span className="brand">
              <span className="brand-mark">0x1</span>
              <span>AI Memory</span>
            </span>

            <div className="topbar-meta">
              <span className="measure">:{daemon?.port ?? DEFAULT_DAEMON_PORT}</span>
              <span className="topbar-sep" aria-hidden="true" />
              {themeToggleButton}
              <span className="topbar-sep" aria-hidden="true" />
              <button
                type="button"
                className="btn btn-ghost"
                onClick={() => void completeOnboarding()}
              >
                Skip to dashboard
              </button>
            </div>
          </div>
        </header>

        <main id="main-content" tabIndex={-1} className="onboarding-main">
          {error ? (
            <div className="callout danger" role="alert" style={{ marginBottom: 'var(--space-md)' }}>
              <span>Daemon unreachable: {error}</span>
              <button type="button" className="btn btn-danger" onClick={() => void refresh()}>
                Retry
              </button>
            </div>
          ) : null}

          <Suspense fallback={<TabFallback label="Loading onboarding" />}>
            <OnboardingPage
              daemon={daemon}
              daemonLoading={loading}
              settings={settings}
              onRefresh={refresh}
              onComplete={completeOnboarding}
            />
          </Suspense>
        </main>
      </div>
    );
  }

  return (
    <div className="shell">
      <a href="#main-content" className="skip-link visually-hidden">
        Skip to main content
      </a>
      <header className="topbar">
        <div className="topbar-inner">
          <a
            href="/"
            className="brand"
            onClick={(e) => {
              e.preventDefault();
              setTab('stream');
            }}
          >
            <span className="brand-mark">0x1</span>
            <span>AI Memory</span>
          </a>

          <nav className="nav" aria-label="Primary">
            <button
              type="button"
              className="nav-btn"
              aria-current={tab === 'stream' ? 'page' : undefined}
              onClick={() => setTab('stream')}
            >
              <IconStream /> Live stream
            </button>
            <button
              type="button"
              className="nav-btn"
              aria-current={tab === 'memories' ? 'page' : undefined}
              onClick={() => setTab('memories')}
            >
              <IconMemory /> Memories
            </button>
            <button
              type="button"
              className="nav-btn"
              aria-current={tab === 'connections' ? 'page' : undefined}
              onClick={() => setTab('connections')}
            >
              <IconPlug /> Connections
            </button>
            <button
              type="button"
              className="nav-btn"
              aria-current={tab === 'engine' ? 'page' : undefined}
              onClick={() => setTab('engine')}
            >
              <IconEngine /> Engine &amp; budget
            </button>
          </nav>

          <div className="topbar-meta">
            <button
              type="button"
              className="cmd-trigger"
              aria-label="Open command palette"
              data-tooltip="Command palette (⌘K)"
              onClick={() => setCmdOpen(true)}
            >
              <span>Jump…</span>
              <span className="kbd" aria-hidden="true">
                ⌘K
              </span>
            </button>
            <span className="topbar-sep" aria-hidden="true" />
            {showUpdatePill && updateStatus?.latest_release ? (
              <>
                <span className="topbar-update-pill">
                  <button
                    type="button"
                    className="topbar-update-btn"
                    onClick={() => {
                      setUpdateModalAuto(false);
                      setUpdateModalOpen(true);
                    }}
                  >
                    Update v{updateStatus.latest_release.version}
                  </button>
                  <button
                    type="button"
                    className="topbar-update-dismiss"
                    aria-label={`Dismiss update v${updateStatus.latest_release.version}`}
                    onClick={() => {
                      const ver = updateStatus.latest_release?.version;
                      if (!ver) return;
                      void api
                        .dismissUpdate(ver)
                        .then(setUpdateStatus)
                        .catch(() => {});
                    }}
                  >
                    <IconClose size={11} />
                  </button>
                </span>
                <span className="topbar-sep" aria-hidden="true" />
              </>
            ) : null}
            <span className="telemetry-status" role="status">
              <span
                className={`signal-square${sseConnected ? '' : ' signal-square--offline'}`}
                aria-hidden="true"
              />
              <span className={sseConnected ? 'telemetry-live' : 'telemetry-offline'}>
                {sseConnected ? 'SSE live' : 'SSE offline'}
              </span>
            </span>
            <span className="topbar-sep" aria-hidden="true" />
            {themeToggleButton}
          </div>
        </div>
      </header>

      <main id="main-content" tabIndex={-1} className="main">
        {error ? (
          <div className="callout danger" role="alert" style={{ marginBottom: 'var(--space-md)' }}>
            <span>Daemon unreachable: {error}</span>
            <button type="button" className="btn btn-danger" onClick={() => void refresh()}>
              Retry
            </button>
          </div>
        ) : null}

        {mismatchedClients.length > 0 && tab !== 'connections' ? (
          <div className="callout warn" style={{ marginBottom: 'var(--space-md)' }} role="status">
            <span>
              Port mismatch detected on {mismatchedClients.map((c) => c.display_name).join(', ')} —
              reconnect to update configs to :{daemon?.port ?? DEFAULT_DAEMON_PORT}.
            </span>
            <button type="button" className="btn" onClick={() => setTab('connections')}>
              Reconnect in Connections
            </button>
          </div>
        ) : null}

        {tab === 'stream' ? (
          <StreamPage
            summary={summary}
            projects={projects}
            connections={connections}
            sseMemoryTick={sseMemoryTick}
            sseSessionTick={sseSessionTick}
            sseTailTick={sseTailTick}
            loading={loading}
            onRefresh={refresh}
            onNavigate={(next, params) => setTab(next, false, params)}
          />
        ) : null}
        {tab === 'memories' ? (
          <Suspense fallback={<TabFallback label="Loading memories" />}>
            <MemoriesPage projects={projects} onChanged={refresh} />
          </Suspense>
        ) : null}
        {tab === 'connections' ? (
          <Suspense fallback={<TabFallback label="Loading connections" />}>
            <ConnectionsPage
              activePort={daemon?.port ?? DEFAULT_DAEMON_PORT}
              onRunOnboarding={() => setTab('onboarding')}
            />
          </Suspense>
        ) : null}
        {tab === 'engine' || engineVisited ? (
          <div hidden={tab !== 'engine'}>
            <Suspense fallback={<TabFallback label="Loading engine settings" />}>
              <EnginePage
                active={tab === 'engine'}
                sseUsageTick={sseUsageTick}
                projects={projects}
                summary={summary}
                daemon={daemon}
                daemonLoading={loading}
                updateStatus={updateStatus}
                onCheckUpdates={handleCheckUpdates}
                onOpenUpdateModal={() => {
                  setUpdateModalAuto(false);
                  setUpdateModalOpen(true);
                }}
                onOpenWhatsNew={() => void handleOpenWhatsNew()}
                onSaved={refresh}
                onDaemonStopped={() => {
                  setDaemonStopped(true);
                  setSseConnected(false);
                  setError(null);
                }}
              />
            </Suspense>
          </div>
        ) : null}
      </main>

      <UpdateModal
        open={updateModalOpen}
        status={updateStatus}
        daemon={daemon}
        autoTriggered={updateModalAuto}
        onClose={() => setUpdateModalOpen(false)}
        onDismissVersion={(ver) => {
          void api
            .dismissUpdate(ver)
            .then(setUpdateStatus)
            .catch(() => undefined);
        }}
        onStatusChange={setUpdateStatus}
      />

      <WhatsNewModal
        open={whatsNewOpen}
        whatsNew={updateStatus?.whats_new ?? null}
        autoTriggered={whatsNewAuto}
        onClose={() => void handleCloseWhatsNew()}
        onRetryFetch={async () => {
          const next = await api.fetchWhatsNew();
          setUpdateStatus(next);
        }}
      />

      <CommandPalette
        open={cmdOpen}
        onClose={() => setCmdOpen(false)}
        actions={commandActions}
      />

      <GlobalTooltip />
    </div>
  );
}
